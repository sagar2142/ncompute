//! Device identity (ADR-0005).
//!
//! Each agent owns an ECDSA P-256 key pair and a self-signed X.509 certificate. Its identity
//! is the SHA-256 of the certificate's SubjectPublicKeyInfo (SPKI fingerprint). The control
//! plane binds `DeviceId ↔ fingerprint` at registration. Peers pin that fingerprint when
//! they verify QUIC handshakes, and the agent signs control-plane challenges with the key.
//!
//! Key storage: an agent's device key ([`DeviceIdentity::load_or_create_device`]) lives in the
//! TPM on Windows when one is ready (non-exportable; its name in `<dir>/device.key.tpm`, see
//! [`tpm`]). Otherwise, and for keys that must be copied (a group host's key, which a backup
//! host takes over), [`keystore`]: on Windows the PKCS#8 key is DPAPI-protected for the
//! current user in `<dir>/device.key.dpapi`; elsewhere it is `<dir>/device.key.pem`, mode
//! 0600. The certificate (public) is `<dir>/device.crt.der`. All live in the per-user data
//! directory.

pub mod keystore;
#[cfg(windows)]
pub mod tpm;

use ring::rand::SystemRandom;
use ring::signature::{
    ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _,
    UnparsedPublicKey,
};
use std::fs;
use std::path::Path;
use std::sync::Arc;

pub const CERT_FILE: &str = "device.crt.der";
/// Domain-separation prefix for control-plane challenge signatures.
pub const CHALLENGE_CONTEXT: &[u8] = b"nc-device-auth-v1";

#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("certificate generation failed: {0}")]
    Rcgen(#[from] rcgen::Error),
    #[error("key rejected: {0}")]
    Key(String),
    #[error("certificate parse failed: {0}")]
    Cert(String),
    #[error("signature failed")]
    Sign,
    #[error("signature invalid")]
    BadSignature,
}

/// SHA-256 fingerprint of a SubjectPublicKeyInfo.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }
    pub fn from_hex(s: &str) -> Result<Self, IdentityError> {
        let v = hex::decode(s).map_err(|e| IdentityError::Cert(e.to_string()))?;
        let a: [u8; 32] = v
            .try_into()
            .map_err(|_| IdentityError::Cert("fingerprint length".into()))?;
        Ok(Self(a))
    }
}

impl std::fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Fingerprint({}…)", &self.to_hex()[..16])
    }
}

impl std::fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// The certificate's SPKI DER bytes and their fingerprint.
pub fn spki_of_cert(cert_der: &[u8]) -> Result<(Vec<u8>, Fingerprint), IdentityError> {
    let (_, cert) = x509_parser::parse_x509_certificate(cert_der)
        .map_err(|e| IdentityError::Cert(e.to_string()))?;
    let spki = cert.tbs_certificate.subject_pki.raw.to_vec();
    let fp = sha256(&spki);
    Ok((spki, Fingerprint(fp)))
}

/// Raw public key (uncompressed EC point) from a certificate, for signature verification.
pub fn public_key_of_cert(cert_der: &[u8]) -> Result<Vec<u8>, IdentityError> {
    let (_, cert) = x509_parser::parse_x509_certificate(cert_der)
        .map_err(|e| IdentityError::Cert(e.to_string()))?;
    Ok(cert
        .tbs_certificate
        .subject_pki
        .subject_public_key
        .data
        .to_vec())
}

fn sha256(b: &[u8]) -> [u8; 32] {
    let d = ring::digest::digest(&ring::digest::SHA256, b);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

/// Message signed for control-plane device authentication.
pub fn challenge_message(device_id: &str, nonce: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(CHALLENGE_CONTEXT.len() + 1 + device_id.len() + 1 + nonce.len());
    m.extend_from_slice(CHALLENGE_CONTEXT);
    m.push(0);
    m.extend_from_slice(device_id.as_bytes());
    m.push(0);
    m.extend_from_slice(nonce);
    m
}

/// Verify an ECDSA P-256/SHA-256 (ASN.1 DER) signature.
pub fn verify(public_key: &[u8], msg: &[u8], sig: &[u8]) -> Result<(), IdentityError> {
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, public_key)
        .verify(msg, sig)
        .map_err(|_| IdentityError::BadSignature)
}

/// Where a device's private key is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStorage {
    /// In the TPM, not exportable.
    Tpm,
    /// A file encrypted with DPAPI for this Windows account.
    Dpapi,
    /// A file readable only by this user (mode 0600).
    File,
}

impl std::fmt::Display for KeyStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Tpm => "tpm",
            Self::Dpapi => "dpapi",
            Self::File => "file",
        })
    }
}

enum Key {
    Software {
        signing: EcdsaKeyPair,
        pkcs8_der: Vec<u8>,
        rng: SystemRandom,
    },
    #[cfg(windows)]
    Tpm(tpm::TpmKey),
}

impl Key {
    fn public_key(&self) -> &[u8] {
        match self {
            Self::Software { signing, .. } => signing.public_key().as_ref(),
            #[cfg(windows)]
            Self::Tpm(k) => k.public_key(),
        }
    }

    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, IdentityError> {
        match self {
            Self::Software { signing, rng, .. } => signing
                .sign(rng, msg)
                .map(|s| s.as_ref().to_vec())
                .map_err(|_| IdentityError::Sign),
            #[cfg(windows)]
            Self::Tpm(k) => k.sign(msg),
        }
    }
}

/// A handle that signs with the device key (ECDSA P-256 over SHA-256, ASN.1 DER), for the
/// TLS stack: it works the same whether the key is in memory or in the TPM.
#[derive(Clone)]
pub struct KeySigner(Arc<Key>);

impl KeySigner {
    pub fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, IdentityError> {
        self.0.sign(msg)
    }
}

impl std::fmt::Debug for KeySigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeySigner")
    }
}

/// Lets rcgen self-sign a certificate with a key it cannot read (the TPM's).
#[cfg(windows)]
struct RemoteSigner(KeySigner, Vec<u8>);

#[cfg(windows)]
impl rcgen::RemoteKeyPair for RemoteSigner {
    fn public_key(&self) -> &[u8] {
        &self.1
    }
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        self.0.sign(msg).map_err(|_| rcgen::Error::RemoteKeyError)
    }
    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

pub struct DeviceIdentity {
    key: Arc<Key>,
    cert_der: Vec<u8>,
    fingerprint: Fingerprint,
}

impl std::fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("fingerprint", &self.fingerprint)
            .field("key", &self.key_storage())
            .finish_non_exhaustive()
    }
}

fn self_signed(kp: &rcgen::KeyPair, common_name: &str) -> Result<Vec<u8>, IdentityError> {
    let mut params = rcgen::CertificateParams::new(vec!["nc-device".to_string()])?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, common_name);
    params
        .distinguished_name
        .push(rcgen::DnType::OrganizationName, "Ncompute device");
    Ok(params.self_signed(kp)?.der().to_vec())
}

impl DeviceIdentity {
    /// Write an authenticated backup's key and certificate using the local key protector.
    pub fn restore_key(dir: &Path, pem: &str, cert_der: &[u8]) -> Result<Self, IdentityError> {
        let kp = rcgen::KeyPair::from_pem(pem)?;
        let identity = Self::from_parts(kp.serialize_der(), cert_der.to_vec())?;
        fs::create_dir(dir)?;
        keystore::store_key(dir, pem)?;
        fs::write(dir.join(CERT_FILE), cert_der)?;
        Ok(identity)
    }

    /// Read a key for an encrypted, user-initiated backup.
    pub fn backup_key(dir: &Path) -> Result<Option<String>, IdentityError> {
        keystore::load_key(dir)
    }

    /// Load the identity from `dir`, creating a new key and certificate on first run. The key
    /// is kept by [`keystore`] and can be backed up (a group host's key).
    pub fn load_or_create(dir: &Path, common_name: &str) -> Result<Self, IdentityError> {
        let cert_path = dir.join(CERT_FILE);
        if cert_path.exists()
            && let Some(pem) = keystore::load_key(dir)?
        {
            let cert_der = fs::read(&cert_path)?;
            let kp = rcgen::KeyPair::from_pem(&pem)?;
            return Self::from_parts(kp.serialize_der(), cert_der);
        }
        fs::create_dir_all(dir)?;
        let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
        let cert_der = self_signed(&kp, common_name)?;
        keystore::store_key(dir, &kp.serialize_pem())?;
        fs::write(&cert_path, &cert_der)?;
        tracing::info!(path = %dir.display(), "created new device identity");
        Self::from_parts(kp.serialize_der(), cert_der)
    }

    /// An agent's own identity: like [`Self::load_or_create`], but the key goes into the TPM
    /// when one is ready (Windows). A key kept by an older build moves into the TPM once,
    /// keeping its fingerprint, and the file copy is then destroyed. Without a usable TPM, or
    /// with `NC_DEVICE_KEY=software`, it stays with [`keystore`]. A key named in
    /// `device.key.tpm` that the TPM no longer has is an error, never silently replaced.
    pub fn load_or_create_device(dir: &Path, common_name: &str) -> Result<Self, IdentityError> {
        #[cfg(windows)]
        {
            let cert_path = dir.join(CERT_FILE);
            let named = dir.join(tpm::KEY_FILE_TPM);
            if named.is_file() {
                let name = fs::read_to_string(&named)?;
                let key = tpm::TpmKey::open(name.trim())?;
                return Self::with_key(Key::Tpm(key), fs::read(&cert_path)?);
            }
            if std::env::var("NC_DEVICE_KEY").as_deref() != Ok("software") {
                return Self::into_tpm(dir, common_name);
            }
        }
        Self::load_or_create(dir, common_name)
    }

    #[cfg(windows)]
    fn into_tpm(dir: &Path, common_name: &str) -> Result<Self, IdentityError> {
        let cert_path = dir.join(CERT_FILE);
        let named = dir.join(tpm::KEY_FILE_TPM);
        // An existing key: import it, keeping the identity the group knows.
        if cert_path.exists() {
            let software = Self::load_or_create(dir, common_name)?;
            let Some(pkcs8) = software.key_pkcs8_der() else {
                return Ok(software);
            };
            let key = match tpm::TpmKey::import(pkcs8, software.public_key()) {
                Ok(k) => k,
                Err(e) => {
                    tracing::info!(error = %e, "device key stays protected by {}: no usable TPM", software.key_storage());
                    return Ok(software);
                }
            };
            let name = key.name().to_string();
            let moved = Self::with_key(Key::Tpm(key), software.cert_der.clone())?;
            moved.self_test()?;
            fs::write(&named, &name)?;
            keystore::remove_key(dir)?;
            tracing::info!(fingerprint = %moved.fingerprint, "device key moved into the TPM");
            return Ok(moved);
        }
        // A new identity: create the key in the TPM, or fall back to the keystore.
        let key = match tpm::TpmKey::create() {
            Ok(k) => k,
            Err(e) => {
                tracing::info!(error = %e, "no usable TPM: device key kept by the keystore");
                return Self::load_or_create(dir, common_name);
            }
        };
        let public = key.public_key().to_vec();
        let name = key.name().to_string();
        let key = Arc::new(Key::Tpm(key));
        let remote =
            rcgen::KeyPair::from_remote(Box::new(RemoteSigner(KeySigner(key.clone()), public)))?;
        let cert_der = self_signed(&remote, common_name)?;
        drop(remote);
        let Ok(key) = Arc::try_unwrap(key) else {
            return Err(IdentityError::Key("TPM key still shared".into()));
        };
        fs::create_dir_all(dir)?;
        let identity = Self::with_key(key, cert_der)?;
        identity.self_test()?;
        fs::write(&cert_path, &identity.cert_der)?;
        fs::write(&named, &name)?;
        tracing::info!(path = %dir.display(), "created new device identity (key in the TPM)");
        Ok(identity)
    }

    /// Sign and verify once: the key in the TPM answers for the certificate's public key.
    #[cfg(windows)]
    fn self_test(&self) -> Result<(), IdentityError> {
        let msg = challenge_message("self-test", b"tpm");
        verify(
            &public_key_of_cert(&self.cert_der)?,
            &msg,
            &self.sign(&msg)?,
        )
    }

    /// Remove a TPM-held key named in `dir` (tests; resetting a device's identity). The files
    /// in `dir` are left to the caller.
    #[cfg(windows)]
    pub fn delete_tpm_key(dir: &Path) -> Result<(), IdentityError> {
        let named = dir.join(tpm::KEY_FILE_TPM);
        if named.is_file() {
            tpm::TpmKey::open(fs::read_to_string(&named)?.trim())?.delete()?;
        }
        Ok(())
    }

    fn from_parts(pkcs8_der: Vec<u8>, cert_der: Vec<u8>) -> Result<Self, IdentityError> {
        let rng = SystemRandom::new();
        let signing = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8_der, &rng)
            .map_err(|e| IdentityError::Key(e.to_string()))?;
        Self::with_key(
            Key::Software {
                signing,
                pkcs8_der,
                rng,
            },
            cert_der,
        )
    }

    fn with_key(key: Key, cert_der: Vec<u8>) -> Result<Self, IdentityError> {
        let (_, fingerprint) = spki_of_cert(&cert_der)?;
        // The certificate must carry *our* public key.
        if public_key_of_cert(&cert_der)? != key.public_key() {
            return Err(IdentityError::Key("certificate does not match key".into()));
        }
        Ok(Self {
            key: Arc::new(key),
            cert_der,
            fingerprint,
        })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.fingerprint
    }
    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }
    /// PKCS#8 DER of the private key, when it is in memory (not for a TPM key). Never log or
    /// transmit.
    pub fn key_pkcs8_der(&self) -> Option<&[u8]> {
        match &*self.key {
            Key::Software { pkcs8_der, .. } => Some(pkcs8_der),
            #[cfg(windows)]
            Key::Tpm(_) => None,
        }
    }
    pub fn public_key(&self) -> &[u8] {
        self.key.public_key()
    }
    pub fn key_storage(&self) -> KeyStorage {
        match &*self.key {
            #[cfg(windows)]
            Key::Tpm(_) => KeyStorage::Tpm,
            Key::Software { .. } if keystore::protects_at_rest() => KeyStorage::Dpapi,
            Key::Software { .. } => KeyStorage::File,
        }
    }
    /// A signing handle for the TLS stack.
    pub fn signer(&self) -> KeySigner {
        KeySigner(self.key.clone())
    }

    pub fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, IdentityError> {
        self.key.sign(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_reload_sign_verify() {
        let dir = tempfile::tempdir().unwrap();
        let a = DeviceIdentity::load_or_create(dir.path(), "test-device").unwrap();
        let b = DeviceIdentity::load_or_create(dir.path(), "ignored-on-reload").unwrap();
        assert_eq!(
            a.fingerprint(),
            b.fingerprint(),
            "reload must keep identity"
        );

        let msg = challenge_message("device-1", b"nonce");
        let sig = a.sign(&msg).unwrap();
        let pk = public_key_of_cert(b.cert_der()).unwrap();
        verify(&pk, &msg, &sig).unwrap();
        assert!(verify(&pk, &challenge_message("device-2", b"nonce"), &sig).is_err());
    }

    #[test]
    fn key_on_disk_is_not_plaintext_where_protection_exists() {
        let dir = tempfile::tempdir().unwrap();
        let a = DeviceIdentity::load_or_create(dir.path(), "d").unwrap();
        let mut stored = Vec::new();
        for e in fs::read_dir(dir.path()).unwrap().flatten() {
            if e.file_name() != CERT_FILE {
                stored.push((e.file_name(), fs::read(e.path()).unwrap()));
            }
        }
        assert_eq!(stored.len(), 1, "exactly one key file");
        let (name, bytes) = &stored[0];
        let has_pem = bytes.windows(11).any(|w| w == b"PRIVATE KEY");
        let has_der = bytes
            .windows(a.key_pkcs8_der().unwrap().len())
            .any(|w| w == a.key_pkcs8_der().unwrap());
        if keystore::protects_at_rest() {
            assert_eq!(name, keystore::KEY_FILE_PROTECTED);
            assert!(!has_pem && !has_der, "key readable on disk");
        } else {
            assert_eq!(name, keystore::KEY_FILE_PLAIN);
        }
    }

    #[test]
    fn legacy_plaintext_key_is_migrated() {
        let dir = tempfile::tempdir().unwrap();
        let a = DeviceIdentity::load_or_create(dir.path(), "d").unwrap();
        // Recreate what an older build left: the PEM in the clear.
        let pem = rcgen::KeyPair::try_from(a.key_pkcs8_der().unwrap())
            .unwrap()
            .serialize_pem();
        let _ = fs::remove_file(dir.path().join(keystore::KEY_FILE_PROTECTED));
        fs::write(dir.path().join(keystore::KEY_FILE_PLAIN), pem).unwrap();
        let b = DeviceIdentity::load_or_create(dir.path(), "d").unwrap();
        assert_eq!(
            a.fingerprint(),
            b.fingerprint(),
            "same identity after migration"
        );
        if keystore::protects_at_rest() {
            assert!(!dir.path().join(keystore::KEY_FILE_PLAIN).exists());
            assert!(dir.path().join(keystore::KEY_FILE_PROTECTED).exists());
        }
    }

    #[test]
    fn protected_secrets_roundtrip_and_reject_tampering() {
        let secret = b"session-token-0123456789";
        let c = keystore::protect(secret).unwrap();
        assert_eq!(keystore::unprotect(&c).unwrap(), secret);
        if keystore::protects_at_rest() {
            assert!(!c.windows(secret.len()).any(|w| w == secret));
            let mut bad = c.clone();
            let mid = bad.len() / 2;
            bad[mid] ^= 0x55;
            assert!(keystore::unprotect(&bad).is_err());
        }
    }

    /// Deletes a TPM key a test created, even when the test fails.
    struct TpmCleanup<'a>(&'a Path);
    impl Drop for TpmCleanup<'_> {
        fn drop(&mut self) {
            #[cfg(windows)]
            let _ = DeviceIdentity::delete_tpm_key(self.0);
            #[cfg(not(windows))]
            let _ = self.0;
        }
    }

    #[test]
    fn a_device_key_is_created_in_the_tpm_when_one_is_ready() {
        let dir = tempfile::tempdir().unwrap();
        let _cleanup = TpmCleanup(dir.path());
        let a = DeviceIdentity::load_or_create_device(dir.path(), "tpm-device").unwrap();
        let b = DeviceIdentity::load_or_create_device(dir.path(), "ignored").unwrap();
        assert_eq!(
            a.fingerprint(),
            b.fingerprint(),
            "reload keeps the identity"
        );
        // A TPM busy at the first start (other processes using it) leaves the key in the
        // keystore; the next start moves it into the TPM, keeping the identity.
        assert!(
            a.key_storage() == b.key_storage() || b.key_storage() == KeyStorage::Tpm,
            "{} then {}",
            a.key_storage(),
            b.key_storage()
        );
        let msg = challenge_message("device-1", b"nonce");
        verify(
            &public_key_of_cert(b.cert_der()).unwrap(),
            &msg,
            &a.sign(&msg).unwrap(),
        )
        .unwrap();
        verify(
            &public_key_of_cert(a.cert_der()).unwrap(),
            &msg,
            &b.signer().sign(&msg).unwrap(),
        )
        .unwrap();
        if b.key_storage() == KeyStorage::Tpm {
            assert!(b.key_pkcs8_der().is_none(), "a TPM key is not readable");
            let files: Vec<_> = fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .map(|e| e.file_name().into_string().unwrap())
                .collect();
            assert!(
                !files
                    .iter()
                    .any(|f| f == keystore::KEY_FILE_PROTECTED || f == keystore::KEY_FILE_PLAIN),
                "{files:?}"
            );
        }
        eprintln!("device key storage: {}", b.key_storage());
    }

    #[test]
    fn an_older_key_moves_into_the_tpm_keeping_its_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let _cleanup = TpmCleanup(dir.path());
        let old = DeviceIdentity::load_or_create(dir.path(), "older-build").unwrap();
        let moved = DeviceIdentity::load_or_create_device(dir.path(), "older-build").unwrap();
        assert_eq!(
            old.fingerprint(),
            moved.fingerprint(),
            "the group's pin stays valid"
        );
        let msg = challenge_message("device-1", b"nonce");
        verify(old.public_key(), &msg, &moved.sign(&msg).unwrap()).unwrap();
        eprintln!("moved key storage: {}", moved.key_storage());
        if moved.key_storage() == KeyStorage::Tpm {
            assert!(
                !dir.path().join(keystore::KEY_FILE_PROTECTED).exists(),
                "file copy destroyed"
            );
            let again = DeviceIdentity::load_or_create_device(dir.path(), "x").unwrap();
            assert_eq!(again.key_storage(), KeyStorage::Tpm);
            assert_eq!(again.fingerprint(), old.fingerprint());
        }
    }

    #[test]
    fn distinct_devices_have_distinct_fingerprints() {
        let d1 = tempfile::tempdir().unwrap();
        let d2 = tempfile::tempdir().unwrap();
        let a = DeviceIdentity::load_or_create(d1.path(), "a").unwrap();
        let b = DeviceIdentity::load_or_create(d2.path(), "b").unwrap();
        assert_ne!(a.fingerprint(), b.fingerprint());
        assert_eq!(spki_of_cert(a.cert_der()).unwrap().1, a.fingerprint());
        assert_eq!(
            Fingerprint::from_hex(&a.fingerprint().to_hex()).unwrap(),
            a.fingerprint()
        );
    }
}
