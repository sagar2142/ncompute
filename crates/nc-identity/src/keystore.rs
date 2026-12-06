//! Secrets at rest (threat model T9, T10).
//!
//! - **Windows:** DPAPI (`CryptProtectData`) in the current user's scope, with an
//!   application-specific entropy value. The ciphertext is bound to this Windows account on
//!   this machine: copying the file to another account or machine does not reveal the key.
//!   It does not protect against malware already running as the same user (no software key
//!   store can); an agent's device key therefore goes into the TPM when one is ready
//!   (`crate::tpm`), and this store keeps keys that must be copied (a group host's key).
//! - **Other platforms:** the plaintext file, created with mode 0600.
//!
//! The device key lives in `device.key.dpapi` on Windows and `device.key.pem` elsewhere. A
//! plaintext key left by an older build on Windows is migrated on first load: encrypted,
//! then overwritten with zeros and removed.

use crate::IdentityError;
use std::fs;
use std::path::Path;

pub const KEY_FILE_PLAIN: &str = "device.key.pem";
pub const KEY_FILE_PROTECTED: &str = "device.key.dpapi";

/// The device key's PEM, if one is stored in `dir`.
pub(crate) fn load_key(dir: &Path) -> Result<Option<String>, IdentityError> {
    let plain = dir.join(KEY_FILE_PLAIN);
    if cfg!(windows) {
        let protected = dir.join(KEY_FILE_PROTECTED);
        if protected.is_file() {
            let pem = unprotect(&fs::read(&protected)?)?;
            return String::from_utf8(pem)
                .map(Some)
                .map_err(|_| IdentityError::Key("stored key is not PEM".into()));
        }
        if plain.is_file() {
            let pem = fs::read_to_string(&plain)?;
            write_atomic(&protected, &protect(pem.as_bytes())?)?;
            scrub(&plain)?;
            tracing::info!(path = %protected.display(), "device key migrated to DPAPI protection");
            return Ok(Some(pem));
        }
        return Ok(None);
    }
    if plain.is_file() {
        return Ok(Some(fs::read_to_string(&plain)?));
    }
    Ok(None)
}

/// Store a new device key's PEM in `dir` (replacing any previous one).
pub(crate) fn store_key(dir: &Path, pem: &str) -> Result<(), IdentityError> {
    if cfg!(windows) {
        write_atomic(&dir.join(KEY_FILE_PROTECTED), &protect(pem.as_bytes())?)?;
        let plain = dir.join(KEY_FILE_PLAIN);
        if plain.exists() {
            scrub(&plain)?;
        }
        return Ok(());
    }
    write_private(&dir.join(KEY_FILE_PLAIN), pem.as_bytes())?;
    Ok(())
}

/// Destroy the stored key files in `dir` (overwritten, then removed): the key now lives
/// elsewhere (the TPM).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn remove_key(dir: &Path) -> Result<(), IdentityError> {
    for name in [KEY_FILE_PROTECTED, KEY_FILE_PLAIN] {
        let path = dir.join(name);
        if path.exists() {
            scrub(&path)?;
        }
    }
    Ok(())
}

/// Encrypt a local secret for this user on this machine (Windows: DPAPI). Elsewhere the
/// bytes are returned unchanged; callers store them in files only this user can read.
pub fn protect(plain: &[u8]) -> Result<Vec<u8>, IdentityError> {
    #[cfg(windows)]
    {
        dpapi::protect(plain).map_err(IdentityError::Io)
    }
    #[cfg(not(windows))]
    {
        Ok(plain.to_vec())
    }
}

/// Inverse of [`protect`]. Fails if the data was protected by another user or machine, or
/// was altered.
pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, IdentityError> {
    #[cfg(windows)]
    {
        dpapi::unprotect(data).map_err(|e| IdentityError::Key(format!("DPAPI: {e}")))
    }
    #[cfg(not(windows))]
    {
        Ok(data.to_vec())
    }
}

/// Whether [`protect`] actually encrypts on this platform.
pub const fn protects_at_rest() -> bool {
    cfg!(windows)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        use std::io::Write;
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

/// Overwrite a plaintext secret with zeros before removing it, so the old key does not sit
/// in free clusters of a non-SSD disk as an intact file. (On SSDs and copy-on-write file
/// systems this is best effort.)
fn scrub(path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let len = fs::metadata(path)?.len() as usize;
    {
        let mut f = fs::OpenOptions::new().write(true).open(path)?;
        f.write_all(&vec![0u8; len])?;
        f.sync_all()?;
    }
    fs::remove_file(path)
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let _ = fs::remove_file(path);
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)?;
        f.sync_all()
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes)
    }
}

#[cfg(windows)]
mod dpapi {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    /// Ties ciphertexts to Ncompute: another program of the same user calling DPAPI without
    /// this value cannot decrypt them by accident.
    const ENTROPY: &[u8] = b"ncompute/device-secret/v1";

    fn blob(b: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: b.len() as u32,
            pbData: b.as_ptr().cast_mut(),
        }
    }

    /// Copy the API-allocated output, zero it, and free it.
    fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        let len = out.cbData as usize;
        // SAFETY: on success the API set `pbData` to a LocalAlloc'd buffer of `cbData` bytes,
        // which we own until LocalFree.
        let v = unsafe { std::slice::from_raw_parts(out.pbData, len) }.to_vec();
        // SAFETY: same buffer; zeroed before release because it may hold plaintext.
        unsafe {
            std::ptr::write_bytes(out.pbData, 0, len);
            LocalFree(out.pbData.cast());
        }
        v
    }

    pub fn protect(plain: &[u8]) -> std::io::Result<Vec<u8>> {
        let input = blob(plain);
        let entropy = blob(ENTROPY);
        let desc: Vec<u16> = "Ncompute device secret\0".encode_utf16().collect();
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: every pointer refers to a live buffer for the duration of the call; the API
        // only reads `input`, `entropy` and `desc` and writes `out`.
        let ok = unsafe {
            CryptProtectData(
                &input,
                desc.as_ptr(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(take(out))
    }

    pub fn unprotect(data: &[u8]) -> std::io::Result<Vec<u8>> {
        let input = blob(data);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: as in `protect`; no description is requested back.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(take(out))
    }
}
