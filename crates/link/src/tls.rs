use std::fmt;
use std::sync::Arc;

use rustbox_api::Fingerprint;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{ClientConfig, Resumption};
use rustls::crypto::{CryptoProvider, aws_lc_rs, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{CertificateError, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use tokio_rustls::TlsConnector;

/// Tells whether a fingerprint is the one of the server.
pub(crate) type Verify = Box<dyn Fn(&Fingerprint) -> bool + Send + Sync>;

/// Identifies the public key of a certificate, in DER.
pub fn fingerprint(certificate: &[u8]) -> anyhow::Result<Fingerprint> {
    Ok(key_hash(&CertificateDer::from(certificate))?)
}

fn key_hash(certificate: &CertificateDer<'_>) -> Result<Fingerprint, rustls::Error> {
    Ok(Sha256::digest(ParsedCertificate::try_from(certificate)?.subject_public_key_info()).into())
}

/// The certificate chain isn't validated because it is self-signed: the exact public key
/// is required instead. The signature of the handshake proves the other end holds it.
struct Pinned {
    verify: Verify,
    provider: Arc<CryptoProvider>,
}

impl fmt::Debug for Pinned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Pinned")
    }
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if (self.verify)(&key_hash(certificate)?) { Ok(ServerCertVerified::assertion()) } else { Err(WRONG_SERVER) }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, certificate, signature, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, certificate, signature, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// Nothing else in rustls uses this error: it's how [`is_wrong_server`] recognizes it.
const WRONG_SERVER: rustls::Error = rustls::Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure);

/// Tells whether a handshake failed because the public key was another one.
pub(crate) fn is_wrong_server(e: &std::io::Error) -> bool {
    e.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()) == Some(&WRONG_SERVER)
}

/// The cryptography of both ends, always given explicitly: a default for the whole process
/// would depend on what other libraries do.
pub fn crypto() -> Arc<CryptoProvider> {
    // Unlike ring, it has a post-quantum key exchange, like Go.
    Arc::new(aws_lc_rs::default_provider())
}

/// Encrypts connections with the server that `verify` accepts.
pub(crate) fn connector(verify: Verify) -> anyhow::Result<TlsConnector> {
    let provider = crypto();
    let mut config = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned { verify, provider }))
        .with_no_client_auth();
    config.enable_sni = false; // the name is symbolic
    config.resumption = Resumption::disabled(); // every connection checks the key again
    Ok(TlsConnector::from(Arc::new(config)))
}

#[cfg(test)]
mod tests {
    use rustls::NamedGroup;

    use super::*;
    use crate::testserver::identity;

    /// What is recorded today can't be read tomorrow with a quantum computer.
    #[tokio::test]
    async fn the_key_exchange_is_post_quantum() {
        let id = identity();
        let (a, b) = tokio::io::duplex(1 << 16);
        let name = ServerName::try_from("rustbox.internal").unwrap();
        let connector = connector(Box::new(|_| true)).unwrap();
        let (client, server) = tokio::join!(connector.connect(name, a), id.acceptor().accept(b));
        let (client, server) = (client.unwrap(), server.unwrap());
        for group in [client.get_ref().1.negotiated_key_exchange_group(), server.get_ref().1.negotiated_key_exchange_group()] {
            assert_eq!(group.unwrap().name(), NamedGroup::X25519MLKEM768);
        }
    }

    #[test]
    fn fingerprints() {
        let id = identity();
        let certificate = id.cert.der();
        assert_eq!(fingerprint(certificate).unwrap(), id.fingerprint());
        assert!(fingerprint(&[]).is_err());
        for end in 0..certificate.len() {
            assert!(fingerprint(&certificate[..end]).is_err(), "cut at {end}");
        }
        for i in 0..certificate.len() {
            let mut damaged = certificate.to_vec();
            damaged[i] ^= 0xff;
            let _ = fingerprint(&damaged); // it may be readable, but it can't panic
        }
    }
}
