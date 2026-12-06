//! TLS 1.3 configuration with pinned device identities (ADR-0005).
//!
//! No web PKI. A peer is accepted only if the SHA-256 of its certificate's SPKI equals a
//! fingerprint the control plane issued for a device we share a room with. Handshake
//! signatures are still verified cryptographically against the presented certificate.

use nc_core::DeviceId;
use nc_identity::{DeviceIdentity, Fingerprint, KeySigner, spki_of_cert};
use parking_lot::RwLock;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::sign::CertifiedKey;
use rustls::{DigitallySignedStruct, DistinguishedName, Error, SignatureScheme};
use std::collections::HashMap;
use std::sync::Arc;

/// Fingerprint → device id for every peer we may talk to. Shared and hot-updatable.
pub type PinSet = Arc<RwLock<HashMap<Fingerprint, DeviceId>>>;

/// Every TLS connection Ncompute makes or accepts (peer QUIC and control-plane HTTPS).
///
/// aws-lc-rs with rustls' post-quantum preference: the TLS 1.3 key exchange is the hybrid
/// X25519MLKEM768 (ML-KEM-768, FIPS 203, combined with X25519) whenever the other side offers
/// it, so recorded traffic stays confidential even against a future quantum computer. Peers
/// that do not offer it (older Ncompute builds) still agree on X25519. Signatures (the pinned
/// ECDSA P-256 device keys) are unchanged (ADR-0026).
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// The key exchange groups offered, most preferred first (diagnostics and tests).
pub fn key_exchange_groups() -> Vec<rustls::NamedGroup> {
    provider().kx_groups.iter().map(|g| g.name()).collect()
}

fn fingerprint(cert: &CertificateDer<'_>) -> Result<Fingerprint, Error> {
    spki_of_cert(cert.as_ref())
        .map(|(_, fp)| fp)
        .map_err(|e| Error::General(format!("peer certificate: {e}")))
}

fn tls12_refused() -> Result<HandshakeSignatureValid, Error> {
    Err(Error::PeerIncompatible(
        rustls::PeerIncompatible::Tls12NotOffered,
    ))
}

/// Client side: accept exactly one expected server fingerprint.
#[derive(Debug)]
pub(crate) struct PinnedServer {
    pub expected: Fingerprint,
    pub provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedServer {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if fingerprint(end_entity)? == self.expected {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(Error::General(
                "peer fingerprint does not match the pinned device identity".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        _m: &[u8],
        _c: &CertificateDer<'_>,
        _d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        tls12_refused()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Server side: accept any client whose fingerprint is in the pin set.
#[derive(Debug)]
pub(crate) struct PinnedClients {
    pub pins: PinSet,
    pub provider: Arc<CryptoProvider>,
}

impl ClientCertVerifier for PinnedClients {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        let fp = fingerprint(end_entity)?;
        if self.pins.read().contains_key(&fp) {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(Error::General("client device is not a pinned peer".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        _m: &[u8],
        _c: &CertificateDer<'_>,
        _d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        tls12_refused()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The device's certificate with a signer that asks the identity to sign: the private key
/// may be in the TPM, where rustls cannot read it. TLS 1.3 with a P-256 key signs with
/// ecdsa_secp256r1_sha256 (DER), which is what the identity produces.
fn certified(id: &DeviceIdentity) -> Arc<CertifiedKey> {
    Arc::new(CertifiedKey::new(
        vec![CertificateDer::from(id.cert_der().to_vec())],
        Arc::new(DeviceKey(id.signer())),
    ))
}

#[derive(Debug)]
struct DeviceKey(KeySigner);

impl rustls::sign::SigningKey for DeviceKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn rustls::sign::Signer>> {
        offered
            .contains(&SignatureScheme::ECDSA_NISTP256_SHA256)
            .then(|| Box::new(DeviceSigner(self.0.clone())) as Box<dyn rustls::sign::Signer>)
    }

    fn algorithm(&self) -> rustls::SignatureAlgorithm {
        rustls::SignatureAlgorithm::ECDSA
    }
}

#[derive(Debug)]
struct DeviceSigner(KeySigner);

impl rustls::sign::Signer for DeviceSigner {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        self.0
            .sign(message)
            .map_err(|e| Error::General(format!("device key: {e}")))
    }

    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::ECDSA_NISTP256_SHA256
    }
}

/// Always the device's own certificate, on both sides of a handshake.
#[derive(Debug)]
struct OwnCert(Arc<CertifiedKey>);

impl rustls::server::ResolvesServerCert for OwnCert {
    fn resolve(&self, _: rustls::server::ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

impl rustls::client::ResolvesClientCert for OwnCert {
    fn resolve(&self, _: &[&[u8]], schemes: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        schemes
            .contains(&SignatureScheme::ECDSA_NISTP256_SHA256)
            .then(|| self.0.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

pub(crate) fn server_config(
    id: &DeviceIdentity,
    pins: PinSet,
) -> Result<rustls::ServerConfig, Error> {
    let p = provider();
    let mut cfg = rustls::ServerConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(PinnedClients { pins, provider: p }))
        .with_cert_resolver(Arc::new(OwnCert(certified(id))));
    cfg.alpn_protocols = vec![nc_proto::ALPN.to_vec()];
    Ok(cfg)
}

pub(crate) fn client_config(
    id: &DeviceIdentity,
    expected: Fingerprint,
) -> Result<rustls::ClientConfig, Error> {
    let p = provider();
    let mut cfg = rustls::ClientConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedServer {
            expected,
            provider: p,
        }))
        .with_client_cert_resolver(Arc::new(OwnCert(certified(id))));
    cfg.alpn_protocols = vec![nc_proto::ALPN.to_vec()];
    Ok(cfg)
}

/// Client side of HTTPS to a control plane that has no certificate from a public CA (a
/// laptop hosting a room on a home network): accept exactly the server whose SPKI
/// fingerprint starts with `pin` (16 bytes from a join code, or all 32). Names and CAs are
/// not consulted; the TLS 1.3 handshake signature is still verified against the key.
pub fn pinned_https_client(pin: &[u8]) -> Result<rustls::ClientConfig, Error> {
    if !(16..=32).contains(&pin.len()) {
        return Err(Error::General("a pin is 16 to 32 bytes".into()));
    }
    Ok(https_client_with_verifier(pin))
}

/// Keep a client with a malformed saved pin offline until the owner reconnects.
pub fn denying_https_client() -> rustls::ClientConfig {
    https_client_with_verifier(&[])
}

fn https_client_with_verifier(pin: &[u8]) -> rustls::ClientConfig {
    let p = provider();
    rustls::ClientConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("the aws-lc-rs provider supports TLS 1.3")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedPrefix {
            pin: pin.to_vec(),
            provider: p,
        }))
        .with_no_client_auth()
}

/// HTTPS server side for such a control plane: its own key and self-signed certificate.
pub fn https_server_config(id: &DeviceIdentity) -> Result<rustls::ServerConfig, Error> {
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(OwnCert(certified(id))));
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(cfg)
}

#[derive(Debug)]
struct PinnedPrefix {
    pin: Vec<u8>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedPrefix {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let fp = fingerprint(end_entity)?;
        if (16..=32).contains(&self.pin.len()) && fp.0.starts_with(&self.pin) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(Error::General(
                "the server's key does not match the join code (wrong address, or someone in between)".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        _m: &[u8],
        _c: &CertificateDer<'_>,
        _d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        tls12_refused()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Fingerprint of the peer on an established connection.
pub(crate) fn peer_fingerprint(conn: &quinn::Connection) -> Option<Fingerprint> {
    let any = conn.peer_identity()?;
    let certs = any.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    certs.first().and_then(|c| fingerprint(c).ok())
}
