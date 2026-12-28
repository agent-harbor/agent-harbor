// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The TLS client side of the hub link, for every endpoint (`specs/Voice-Apps.md`
//! § "Pairing and signed requests", "The hub's certificate"): the rustls
//! configuration a [`HubTrust`] decides, before the first request. Behind the
//! `tls` feature; the hub does not enable it.
//!
//! - [`HubTrust::OwnCa`]: the presented certificate whose SHA-256 SPKI is the
//!   link's fingerprint is the sole trust anchor, and the server's certificate
//!   must validate against it for the address in the link (name or IP SAN,
//!   dates, signature), as `ah login` verifies a pinned bootstrap token. The
//!   pinned certificate may be the server's own: a hub that shows one
//!   self-signed certificate. The usual rules still apply to it, so a
//!   certificate marked as a CA is refused as a server's own.
//! - [`HubTrust::PublicRoots`]: the Mozilla roots compiled into the binary
//!   (`webpki-roots`), never the device's own store, so a root installed on the
//!   device does not count.
//!
//! The caller brings the crypto provider: the board uses ring, which builds
//! for its static target; the CLI may use another.

use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use sha2::{Digest as _, Sha256};

use crate::hub_link::HubTrust;

/// What a refusal of the hub's certificate tells the person, on every
/// endpoint: the link is where the expected certificate came from.
pub const COPY_THE_LINK_AGAIN: &str = "Copy the link again from \"Add a device\" on the hub.";

/// The TLS configuration for `trust`, with `provider`; `None` for plain
/// loopback http, which has nothing to verify.
pub fn client_config(trust: &HubTrust, provider: Arc<CryptoProvider>) -> Option<Arc<ClientConfig>> {
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("the crypto provider supports the default TLS versions");
    let config = match trust {
        HubTrust::Loopback => return None,
        HubTrust::PublicRoots => {
            builder.with_root_certificates(public_roots()).with_no_client_auth()
        }
        HubTrust::OwnCa { fingerprint } => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedVerifier {
                fingerprint: fingerprint.clone(),
                provider,
            }))
            .with_no_client_auth(),
    };
    Some(Arc::new(config))
}

/// The public roots compiled into the binary: the only ones a `#public` link
/// is verified against.
pub fn public_roots() -> RootCertStore {
    RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    }
}

/// The SHA-256 of a certificate's SubjectPublicKeyInfo, lower-case hex: the
/// fingerprint a `#fp=` link carries.
pub fn spki_sha256_hex(certificate_der: &[u8]) -> Option<String> {
    let (_, parsed) = x509_parser::parse_x509_certificate(certificate_der).ok()?;
    Some(hex::encode(Sha256::digest(parsed.subject_pki.raw)))
}

/// A `#fp=` link's verifier.
#[derive(Debug)]
struct PinnedVerifier {
    fingerprint: String,
    provider: Arc<CryptoProvider>,
}

impl PinnedVerifier {
    fn algorithms(&self) -> &WebPkiSupportedAlgorithms {
        &self.provider.signature_verification_algorithms
    }

    fn is_pinned(&self, cert: &CertificateDer<'_>) -> bool {
        spki_sha256_hex(cert.as_ref()).as_deref() == Some(self.fingerprint.as_str())
    }
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        // The pinned certificate is one the server presented: a CA after its
        // own, or its own when it shows a single self-signed certificate.
        let (anchor, others): (CertificateDer<'static>, Vec<CertificateDer<'_>>) =
            match intermediates.iter().position(|cert| self.is_pinned(cert)) {
                Some(pinned) => (
                    intermediates[pinned].clone().into_owned(),
                    intermediates
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| *index != pinned)
                        .map(|(_, cert)| cert.clone())
                        .collect(),
                ),
                None if self.is_pinned(end_entity) => {
                    (end_entity.clone().into_owned(), intermediates.to_vec())
                }
                None => {
                    return Err(rustls::Error::General(format!(
                        "the hub's certificate chain has no certificate with the link's \
                         fingerprint {}: this is not the hub the link names, or something is \
                         intercepting the connection. {COPY_THE_LINK_AGAIN}",
                        self.fingerprint
                    )));
                }
            };
        let mut roots = RootCertStore::empty();
        roots.add(anchor)?;
        let inner =
            WebPkiServerVerifier::builder_with_provider(Arc::new(roots), self.provider.clone())
                .build()
                .map_err(|error| rustls::Error::General(format!("verifier: {error}")))?;
        inner.verify_server_cert(end_entity, &others, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, self.algorithms())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, self.algorithms())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms().supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn self_signed() -> CertificateDer<'static> {
        let key = rcgen::KeyPair::generate().unwrap();
        let params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
        params.self_signed(&key).unwrap().der().clone()
    }

    #[test]
    fn a_chain_without_the_pinned_certificate_says_to_copy_the_link_again() {
        let verifier = PinnedVerifier {
            fingerprint: "0123456789abcdef".repeat(4),
            provider: Arc::new(rustls::crypto::ring::default_provider()),
        };
        let leaf = self_signed();
        let other = self_signed();
        let error = verifier
            .verify_server_cert(
                &leaf,
                &[other],
                &ServerName::try_from("127.0.0.1").unwrap(),
                &[],
                UnixTime::now(),
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains(&verifier.fingerprint), "{error}");
        assert!(error.contains(COPY_THE_LINK_AGAIN), "{error}");
    }
}
