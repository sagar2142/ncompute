//! Device keys held by the TPM (Windows: Microsoft Platform Crypto Provider).
//!
//! The private key is created inside the TPM, or imported once from an older DPAPI-protected
//! key, and cannot be exported: copying the data directory, or malware reading the user's
//! files, no longer yields the device key. Signing happens in the TPM (tens of milliseconds),
//! once per peer handshake and per control-plane challenge.
//!
//! The provider stores the key under a name in the user's profile, wrapped by the TPM. That
//! name is kept in `device.key.tpm` next to the certificate (it is not a secret).

use crate::IdentityError;
use std::sync::Mutex;
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_ECCKEY_BLOB, BCryptBuffer, BCryptBufferDesc, NCryptCreatePersistedKey, NCryptDeleteKey,
    NCryptExportKey, NCryptFinalizeKey, NCryptFreeObject, NCryptImportKey, NCryptOpenKey,
    NCryptOpenStorageProvider, NCryptSignHash,
};

pub const KEY_FILE_TPM: &str = "device.key.tpm";

const BCRYPT_ECDSA_PUBLIC_P256_MAGIC: u32 = 0x3153_4345; // "ECS1"
const BCRYPT_ECDSA_PRIVATE_P256_MAGIC: u32 = 0x3253_4345; // "ECS2"
const NCRYPT_DO_NOT_FINALIZE_FLAG: u32 = 0x400;
/// Parameter naming the key a persisted import creates.
const NCRYPTBUFFER_PKCS_KEY_NAME: u32 = 45;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn check(what: &str, hr: i32) -> Result<(), IdentityError> {
    if hr == 0 {
        Ok(())
    } else {
        Err(IdentityError::Key(format!(
            "TPM: {what} failed (0x{:08X})",
            hr as u32
        )))
    }
}

/// An open provider handle, freed on drop.
struct Provider(usize);

impl Provider {
    fn open() -> Result<Self, IdentityError> {
        let mut h = 0usize;
        let name = wide("Microsoft Platform Crypto Provider");
        // SAFETY: `h` is a valid out pointer; `name` is NUL-terminated UTF-16.
        check("opening the Platform Crypto Provider", unsafe {
            NCryptOpenStorageProvider(&mut h, name.as_ptr(), 0)
        })?;
        Ok(Self(h))
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        // SAFETY: the handle came from NCryptOpenStorageProvider and is freed once.
        unsafe { NCryptFreeObject(self.0) };
    }
}

/// A non-exportable ECDSA P-256 key in the TPM.
pub struct TpmKey {
    handle: Mutex<usize>,
    name: String,
    /// Uncompressed public point (0x04 ‖ X ‖ Y), as in certificates.
    public: Vec<u8>,
}

// SAFETY: an NCrypt key handle may be used from any thread; signing is serialized by the mutex.
unsafe impl Send for TpmKey {}
// SAFETY: as above; the handle is only used under the mutex.
unsafe impl Sync for TpmKey {}

impl std::fmt::Debug for TpmKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TpmKey").field("name", &self.name).finish()
    }
}

impl TpmKey {
    /// A new key in the TPM under a fresh name. Fails when no usable TPM is present.
    pub fn create() -> Result<Self, IdentityError> {
        let p = Provider::open()?;
        let name = fresh_name()?;
        let (alg, wname) = (wide("ECDSA_P256"), wide(&name));
        let mut h = 0usize;
        // SAFETY: valid provider handle, out pointer and NUL-terminated strings.
        check("creating the key", unsafe {
            NCryptCreatePersistedKey(p.0, &mut h, alg.as_ptr(), wname.as_ptr(), 0, 0)
        })?;
        // SAFETY: `h` is the key created above.
        if let Err(e) = check("finalizing the key", unsafe { NCryptFinalizeKey(h, 0) }) {
            // SAFETY: free the unfinished key object.
            unsafe { NCryptFreeObject(h) };
            return Err(e);
        }
        Self::from_handle(h, name)
    }

    /// Import an existing P-256 key (PKCS#8 from `ring`/`rcgen`) into the TPM, where it
    /// becomes non-exportable. `public` is its uncompressed point.
    pub fn import(pkcs8_der: &[u8], public: &[u8]) -> Result<Self, IdentityError> {
        let d = p256_scalar(pkcs8_der)?;
        if public.len() != 65 || public[0] != 4 {
            return Err(IdentityError::Key("not an uncompressed P-256 point".into()));
        }
        // BCRYPT_ECCPRIVATE_BLOB: header, X, Y, d.
        let mut blob = Vec::with_capacity(8 + 96);
        blob.extend_from_slice(&BCRYPT_ECDSA_PRIVATE_P256_MAGIC.to_le_bytes());
        blob.extend_from_slice(&32u32.to_le_bytes());
        blob.extend_from_slice(&public[1..]);
        blob.extend_from_slice(d);
        let p = Provider::open()?;
        let name = fresh_name()?;
        let (kind, mut wname) = (wide("ECCPRIVATEBLOB"), wide(&name));
        // The name goes with the import: the provider does not rename a key afterwards.
        let mut param = BCryptBuffer {
            cbBuffer: (wname.len() * 2) as u32,
            BufferType: NCRYPTBUFFER_PKCS_KEY_NAME,
            pvBuffer: wname.as_mut_ptr().cast(),
        };
        let params = BCryptBufferDesc {
            ulVersion: 0,
            cBuffers: 1,
            pBuffers: &mut param,
        };
        let mut h = 0usize;
        let r = (|| {
            // SAFETY: valid provider, parameter list, blob pointer/length and out pointer.
            check("importing the key", unsafe {
                NCryptImportKey(
                    p.0,
                    0,
                    kind.as_ptr(),
                    &params,
                    &mut h,
                    blob.as_ptr(),
                    blob.len() as u32,
                    NCRYPT_DO_NOT_FINALIZE_FLAG,
                )
            })?;
            // SAFETY: `h` is the imported key.
            check("finalizing the imported key", unsafe {
                NCryptFinalizeKey(h, 0)
            })
        })();
        blob.fill(0);
        if let Err(e) = r {
            if h != 0 {
                // SAFETY: free the unfinished key object.
                unsafe { NCryptFreeObject(h) };
            }
            return Err(e);
        }
        let key = Self::from_handle(h, name)?;
        if key.public != public {
            let _ = key.delete();
            return Err(IdentityError::Key(
                "TPM import changed the public key".into(),
            ));
        }
        Ok(key)
    }

    /// Open the key named in `device.key.tpm`.
    pub fn open(name: &str) -> Result<Self, IdentityError> {
        let p = Provider::open()?;
        let wname = wide(name);
        let mut h = 0usize;
        // SAFETY: valid provider handle, out pointer and NUL-terminated name.
        check("opening the device key", unsafe {
            NCryptOpenKey(p.0, &mut h, wname.as_ptr(), 0, 0)
        })?;
        Self::from_handle(h, name.to_string())
    }

    fn from_handle(h: usize, name: String) -> Result<Self, IdentityError> {
        // On error, dropping `key` frees the handle.
        let mut key = Self {
            handle: Mutex::new(h),
            name,
            public: Vec::new(),
        };
        key.public = key.export_public()?;
        Ok(key)
    }

    fn export_public(&self) -> Result<Vec<u8>, IdentityError> {
        let h = *self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let kind = wide("ECCPUBLICBLOB");
        let mut buf = [0u8; 8 + 64];
        let mut len = 0u32;
        // SAFETY: valid key handle, output buffer and length pointers.
        check("reading the public key", unsafe {
            NCryptExportKey(
                h,
                0,
                kind.as_ptr(),
                std::ptr::null(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut len,
                0,
            )
        })?;
        let hdr_len = std::mem::size_of::<BCRYPT_ECCKEY_BLOB>();
        let magic = u32::from_le_bytes(buf[0..4].try_into().unwrap_or_default());
        let cb = u32::from_le_bytes(buf[4..8].try_into().unwrap_or_default());
        if magic != BCRYPT_ECDSA_PUBLIC_P256_MAGIC || cb != 32 || len as usize != hdr_len + 64 {
            return Err(IdentityError::Key("TPM key is not ECDSA P-256".into()));
        }
        let mut out = Vec::with_capacity(65);
        out.push(4);
        out.extend_from_slice(&buf[hdr_len..hdr_len + 64]);
        Ok(out)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn public_key(&self) -> &[u8] {
        &self.public
    }

    /// ECDSA P-256 over SHA-256 of `msg`, ASN.1 DER encoded (as TLS and X.509 expect).
    pub fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, IdentityError> {
        let digest = ring::digest::digest(&ring::digest::SHA256, msg);
        let h = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let mut sig = [0u8; 64];
        let mut len = 0u32;
        // SAFETY: valid key handle; hash and signature buffers with their lengths.
        check("signing", unsafe {
            NCryptSignHash(
                *h,
                std::ptr::null(),
                digest.as_ref().as_ptr(),
                32,
                sig.as_mut_ptr(),
                sig.len() as u32,
                &mut len,
                0,
            )
        })?;
        if len != 64 {
            return Err(IdentityError::Sign);
        }
        Ok(der_signature(&sig[..32], &sig[32..]))
    }

    /// Remove the key from the TPM's store (tests; a device that resets its identity).
    pub fn delete(self) -> Result<(), IdentityError> {
        let h = std::mem::take(&mut *self.handle.lock().unwrap_or_else(|e| e.into_inner()));
        // SAFETY: NCryptDeleteKey frees the handle as well; it is not used again.
        check("deleting the key", unsafe { NCryptDeleteKey(h, 0) })
    }
}

impl Drop for TpmKey {
    fn drop(&mut self) {
        let h = *self.handle.get_mut().unwrap_or_else(|e| e.into_inner());
        if h != 0 {
            // SAFETY: the handle came from NCrypt and is freed once.
            unsafe { NCryptFreeObject(h) };
        }
    }
}

fn fresh_name() -> Result<String, IdentityError> {
    use ring::rand::SecureRandom;
    let mut b = [0u8; 12];
    ring::rand::SystemRandom::new()
        .fill(&mut b)
        .map_err(|_| IdentityError::Key("no randomness".into()))?;
    Ok(format!("Ncompute device {}", hex::encode(b)))
}

/// The private scalar of a P-256 PKCS#8 key (ECPrivateKey: version 1, then the 32-byte key).
fn p256_scalar(pkcs8: &[u8]) -> Result<&[u8], IdentityError> {
    const MARK: [u8; 5] = [0x02, 0x01, 0x01, 0x04, 0x20];
    pkcs8
        .windows(MARK.len())
        .position(|w| w == MARK)
        .and_then(|i| pkcs8.get(i + MARK.len()..i + MARK.len() + 32))
        .ok_or_else(|| IdentityError::Key("not a P-256 PKCS#8 key".into()))
}

/// `Ecdsa-Sig-Value ::= SEQUENCE { r INTEGER, s INTEGER }` from big-endian r and s.
fn der_signature(r: &[u8], s: &[u8]) -> Vec<u8> {
    fn int(v: &[u8]) -> Vec<u8> {
        let v = &v[v.iter().position(|&b| b != 0).unwrap_or(v.len() - 1)..];
        let mut out = vec![0x02];
        if v[0] & 0x80 != 0 {
            out.push(v.len() as u8 + 1);
            out.push(0);
        } else {
            out.push(v.len() as u8);
        }
        out.extend_from_slice(v);
        out
    }
    let (r, s) = (int(r), int(s));
    let mut out = vec![0x30, (r.len() + s.len()) as u8];
    out.extend(r);
    out.extend(s);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn der_signatures_are_minimal_integers() {
        let mut r = [0u8; 32];
        r[31] = 1;
        let s = [0xFFu8; 32];
        let d = der_signature(&r, &s);
        assert_eq!(&d[..5], &[0x30, 3 + 35, 0x02, 0x01, 0x01]);
        assert_eq!(&d[5..8], &[0x02, 33, 0x00]);
        assert_eq!(d.len(), 2 + 3 + 35);
    }
}
