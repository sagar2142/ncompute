//! Device identity (ADR-0005).
//!
//! Each agent owns an ECDSA P-256 key pair and a self-signed X.509 certificate. Its identity
//! is the SHA-256 of the certificate's SubjectPublicKeyInfo (SPKI fingerprint). The control
//! plane binds `DeviceId ↔ fingerprint` at registration. Peers pin that fingerprint when
//! they verify QUIC handshakes, and the agent signs control-plane challenges with the key.
//!
//! Key storage: `<dir>/device.key.pem` holds the PKCS#8 key and `<dir>/device.crt.der` the
//! certificate. Files are created inside the per-user data directory. On Linux the key is
//! chmod 0600. Windows relies on the user-profile ACL; DPAPI wrapping is tracked in
//! the threat model (T9).

use ring::rand::SystemRandom;
use ring::signature::{
    ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _,
    UnparsedPublicKey,
};
use std::fs;
use std::path::Path;

pub const KEY_FILE: &str = "device.key.pem";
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

pub struct DeviceIdentity {
    signing: EcdsaKeyPair,
    pkcs8_der: Vec<u8>,
    cert_der: Vec<u8>,
    fingerprint: Fingerprint,
    rng: SystemRandom,
}

impl std::fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

impl DeviceIdentity {
    /// Load the identity from `dir`, creating a new key and certificate on first run.
    pub fn load_or_create(dir: &Path, common_name: &str) -> Result<Self, IdentityError> {
        let key_path = dir.join(KEY_FILE);
        let cert_path = dir.join(CERT_FILE);
        if key_path.exists() && cert_path.exists() {
            let pem = fs::read_to_string(&key_path)?;
            let cert_der = fs::read(&cert_path)?;
            let kp = rcgen::KeyPair::from_pem(&pem)?;
            return Self::from_parts(kp.serialize_der(), cert_der);
        }
        fs::create_dir_all(dir)?;
        let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
        let mut params = rcgen::CertificateParams::new(vec!["nc-device".to_string()])?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, common_name);
        params
            .distinguished_name
            .push(rcgen::DnType::OrganizationName, "Ncompute device");
        let cert = params.self_signed(&kp)?;
        let cert_der = cert.der().to_vec();
        write_private(&key_path, kp.serialize_pem().as_bytes())?;
        fs::write(&cert_path, &cert_der)?;
        tracing::info!(path = %dir.display(), "created new device identity");
        Self::from_parts(kp.serialize_der(), cert_der)
    }

    fn from_parts(pkcs8_der: Vec<u8>, cert_der: Vec<u8>) -> Result<Self, IdentityError> {
        let rng = SystemRandom::new();
        let signing = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8_der, &rng)
            .map_err(|e| IdentityError::Key(e.to_string()))?;
        let (_, fingerprint) = spki_of_cert(&cert_der)?;
        // The certificate must carry *our* public key.
        let cert_pk = public_key_of_cert(&cert_der)?;
        if cert_pk != signing.public_key().as_ref() {
            return Err(IdentityError::Key("certificate does not match key".into()));
        }
        Ok(Self {
            signing,
            pkcs8_der,
            cert_der,
            fingerprint,
            rng,
        })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.fingerprint
    }
    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }
    /// PKCS#8 DER of the private key (for the TLS stack). Never log or transmit.
    pub fn key_pkcs8_der(&self) -> &[u8] {
        &self.pkcs8_der
    }
    pub fn public_key(&self) -> &[u8] {
        self.signing.public_key().as_ref()
    }

    pub fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, IdentityError> {
        self.signing
            .sign(&self.rng, msg)
            .map(|s| s.as_ref().to_vec())
            .map_err(|_| IdentityError::Sign)
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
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
