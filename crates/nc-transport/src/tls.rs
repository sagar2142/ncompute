//! TLS 1.3 configuration with pinned device identities (ADR-0005).
//!
//! No web PKI. A peer is accepted only if the SHA-256 of its certificate's SPKI equals a
//! fingerprint the control plane issued for a device we share a room with. Handshake
//! signatures are still verified cryptographically against the presented certificate.

use nc_core::DeviceId;
use nc_identity::{DeviceIdentity, Fingerprint, spki_of_cert};
use parking_lot::RwLock;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, Error, SignatureScheme};
use std::collections::HashMap;
use std::sync::Arc;

/// Fingerprint → device id for every peer we may talk to. Shared and hot-updatable.
pub type PinSet = Arc<RwLock<HashMap<Fingerprint, DeviceId>>>;

pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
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

fn chain(id: &DeviceIdentity) -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
    (
        vec![CertificateDer::from(id.cert_der().to_vec())],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(id.key_pkcs8_der().to_vec())),
    )
}

pub(crate) fn server_config(
    id: &DeviceIdentity,
    pins: PinSet,
) -> Result<rustls::ServerConfig, Error> {
    let p = provider();
    let (certs, key) = chain(id);
    let mut cfg = rustls::ServerConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(PinnedClients { pins, provider: p }))
        .with_single_cert(certs, key)?;
    cfg.alpn_protocols = vec![nc_proto::ALPN.to_vec()];
    Ok(cfg)
}

pub(crate) fn client_config(
    id: &DeviceIdentity,
    expected: Fingerprint,
) -> Result<rustls::ClientConfig, Error> {
    let p = provider();
    let (certs, key) = chain(id);
    let mut cfg = rustls::ClientConfig::builder_with_provider(p.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedServer {
            expected,
            provider: p,
        }))
        .with_client_auth_cert(certs, key)?;
    cfg.alpn_protocols = vec![nc_proto::ALPN.to_vec()];
    Ok(cfg)
}

/// Fingerprint of the peer on an established connection.
pub(crate) fn peer_fingerprint(conn: &quinn::Connection) -> Option<Fingerprint> {
    let any = conn.peer_identity()?;
    let certs = any.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    certs.first().and_then(|c| fingerprint(c).ok())
}
