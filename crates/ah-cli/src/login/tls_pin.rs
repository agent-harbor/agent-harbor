// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Trust on first use by fingerprint, for a hub with its own TLS root
//! (`tls_mode = "internal-ca"`; `specs/One-Click-Cloud-Launchers.md` §
//! "Automatic TLS Provisioning" and § "CLI & WebUI Redemption", step 1).
//!
//! The bootstrap token `bootstrap_v1_<secret>_fp_<sha256>` carries the SHA-256
//! of the hub's root CA's SubjectPublicKeyInfo. [`PinnedTrust`] is the TLS
//! verification of the one connection that redeems the token:
//!
//! 1. the server must present a certificate chain that contains a certificate
//!    whose SPKI hashes to the pinned value (the appliance's chain file ends
//!    with its root, `ah_rest_server::tls_internal`);
//! 2. that certificate is then the *only* trust anchor: the server's
//!    certificate must validate against it for the host or IP the user typed
//!    (name or `iPAddress` SAN), at the current time, with the ordinary
//!    WebPKI rules; and the handshake signatures are verified as usual.
//!
//! Nothing but this chain is trusted for the connection, not even the system
//! roots, and a chain without the pinned certificate fails the handshake
//! before a byte of HTTP (so before the token) is sent. The verified root is
//! kept so the caller can save it for later connections.
//!
//! This is the same shape as pinning a CA in `curl --pinnedpubkey` combined
//! with `--cacert`, specified in RFC 7469 §2.4 (SPKI fingerprints) but taken
//! from the token rather than from a header the server chose.

use std::sync::{Arc, Mutex};

use ah_rest_server::tls_internal::spki_sha256_hex;
use anyhow::{Context, Result, bail};
use base64::Engine as _;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, RootCertStore, SignatureScheme};

/// Length of a hex SHA-256.
const FINGERPRINT_HEX_LEN: usize = 64;

/// What the verifier concluded, readable after the connection attempt.
#[derive(Debug, Default)]
struct Outcome {
    /// The pinned certificate (DER), once the chain verified against it.
    verified_root: Option<CertificateDer<'static>>,
    /// Why the chain was refused, for the message the user sees.
    refusal: Option<Refusal>,
}

/// Why a presented chain was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// No certificate of the chain has the pinned fingerprint.
    NoPinnedCertificate,
    /// The pinned certificate is present but the server's certificate does not
    /// validate against it (wrong name or address, expired, not signed by it).
    Unverifiable(String),
}

/// The verification state of one pinned connection.
#[derive(Clone)]
pub(crate) struct PinnedTrust {
    fingerprint: Arc<str>,
    outcome: Arc<Mutex<Outcome>>,
}

impl PinnedTrust {
    /// A pin for `fingerprint_hex` (64 hexadecimal characters; case ignored).
    pub(crate) fn new(fingerprint_hex: &str) -> Result<Self> {
        let fingerprint = fingerprint_hex.trim().to_ascii_lowercase();
        if fingerprint.len() != FINGERPRINT_HEX_LEN
            || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            bail!(
                "the bootstrap token's TLS pin is not a SHA-256 fingerprint (expected \
                 {FINGERPRINT_HEX_LEN} hexadecimal characters after `_fp_`): copy the token \
                 again from `sudo ah server bootstrap-token`"
            );
        }
        Ok(Self {
            fingerprint: fingerprint.into(),
            outcome: Arc::new(Mutex::new(Outcome::default())),
        })
    }

    /// The pinned fingerprint, lowercase hex.
    #[cfg(test)]
    pub(crate) fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// An HTTP client whose TLS verification is this pin and nothing else.
    pub(crate) fn http_client(&self, timeout: std::time::Duration) -> Result<reqwest::Client> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier = PinnedVerifier {
            trust: self.clone(),
            provider: provider.clone(),
        };
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("TLS configuration")?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        // The redemption is a single request: HTTP/1.1.
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        reqwest::Client::builder()
            .use_preconfigured_tls(config)
            .timeout(timeout)
            // The token must reach the server the user named, not a redirect
            // target, and an environment proxy would see the (pinned) tunnel
            // end somewhere else.
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .context("build the pinned HTTPS client")
    }

    /// The reason the chain was refused, if it was.
    pub(crate) fn refusal(&self) -> Option<Refusal> {
        self.outcome.lock().ok().and_then(|outcome| outcome.refusal.clone())
    }

    /// The pinned root as PEM, once a connection verified against it.
    pub(crate) fn verified_root_pem(&self) -> Option<String> {
        let outcome = self.outcome.lock().ok()?;
        outcome.verified_root.as_ref().map(|der| pem_encode_certificate(der.as_ref()))
    }

    /// The message for a connection that failed while this pin was in force:
    /// the pin's own refusal when it made one, else `None` (the failure was
    /// something else: the network, a timeout).
    pub(crate) fn refusal_message(&self, host: &str) -> Option<String> {
        Some(match self.refusal()? {
            Refusal::NoPinnedCertificate => format!(
                "the TLS certificate chain presented by {host} does not contain the root CA \
                 pinned by the bootstrap token (fingerprint sha256:{}). Refusing to send the \
                 token: either this is not the hub the token was issued for, or something is \
                 intercepting the connection. Copy the token again from `sudo ah server \
                 bootstrap-token` on the hub",
                self.fingerprint
            ),
            Refusal::Unverifiable(reason) => format!(
                "{host} presents the pinned root CA, but its certificate does not validate \
                 against it for the address you gave ({reason}). Refusing to send the token. \
                 Use an address the hub's certificate covers, or re-issue it with \
                 `ah server tls-internal --tls-san <address>` on the hub"
            ),
        })
    }
}

impl std::fmt::Debug for PinnedTrust {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedTrust").field("fingerprint", &self.fingerprint).finish()
    }
}

/// The rustls verifier behind [`PinnedTrust::http_client`].
#[derive(Debug)]
struct PinnedVerifier {
    trust: PinnedTrust,
    provider: Arc<CryptoProvider>,
}

impl PinnedVerifier {
    fn refuse(&self, refusal: Refusal, error: rustls::Error) -> rustls::Error {
        if let Ok(mut outcome) = self.trust.outcome.lock() {
            outcome.refusal = Some(refusal);
        }
        error
    }

    fn algorithms(&self) -> &WebPkiSupportedAlgorithms {
        &self.provider.signature_verification_algorithms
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
        // Step 1: the pinned certificate must be one the server presented.
        let pinned = intermediates.iter().position(|cert| {
            spki_sha256_hex(cert.as_ref()).is_ok_and(|fp| fp == *self.trust.fingerprint)
        });
        let Some(pinned) = pinned else {
            return Err(self.refuse(
                Refusal::NoPinnedCertificate,
                rustls::Error::General("no certificate with the pinned fingerprint".into()),
            ));
        };
        // Step 2: it is the sole trust anchor, and the server certificate (via
        // whatever other intermediates were sent) must validate against it.
        let root = intermediates[pinned].clone().into_owned();
        let mut roots = RootCertStore::empty();
        roots.add(root.clone()).map_err(|error| {
            self.refuse(
                Refusal::Unverifiable(format!("the pinned certificate is unusable: {error}")),
                error_general("the pinned certificate is unusable"),
            )
        })?;
        let others: Vec<CertificateDer<'_>> = intermediates
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != pinned)
            .map(|(_, cert)| cert.clone())
            .collect();
        let inner =
            WebPkiServerVerifier::builder_with_provider(Arc::new(roots), self.provider.clone())
                .build()
                .map_err(|error| error_general(&format!("verifier: {error}")))?;
        match inner.verify_server_cert(end_entity, &others, server_name, ocsp_response, now) {
            Ok(verified) => {
                if let Ok(mut outcome) = self.trust.outcome.lock() {
                    outcome.verified_root = Some(root);
                    outcome.refusal = None;
                }
                Ok(verified)
            }
            Err(error) => Err(self.refuse(Refusal::Unverifiable(error.to_string()), error)),
        }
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

fn error_general(message: &str) -> rustls::Error {
    rustls::Error::General(message.to_string())
}

/// A PEM `CERTIFICATE` block for `der` (RFC 7468 §5: base64, 64-column lines).
pub(crate) fn pem_encode_certificate(der: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(der);
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in encoded.as_bytes().chunks(64) {
        // Base64 output is ASCII.
        pem.push_str(std::str::from_utf8(line).unwrap_or_default());
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_must_be_64_hex_characters() {
        assert!(PinnedTrust::new(&"AB".repeat(32)).is_ok());
        assert_eq!(
            PinnedTrust::new(&"AB".repeat(32)).unwrap().fingerprint(),
            "ab".repeat(32)
        );
        for bad in [
            "",
            "abc",
            &"zz".repeat(32),
            &"ab".repeat(31),
            &"ab".repeat(33),
        ] {
            let error = PinnedTrust::new(bad).unwrap_err();
            assert!(format!("{error:#}").contains("SHA-256"), "{bad}: {error:#}");
        }
    }

    #[test]
    fn pem_encoding_round_trips_through_the_pem_reader() {
        let der: Vec<u8> = (0..200u8).collect();
        let pem = pem_encode_certificate(&der);
        assert!(pem.lines().all(|line| line.len() <= 64 || line.starts_with("-----")));
        let parsed: Vec<_> =
            rustls_pemfile::certs(&mut pem.as_bytes()).collect::<Result<_, _>>().unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].as_ref(), der.as_slice());
    }

    /// A TLS server on a loopback port that presents `chain_file` with
    /// `key_file` and answers every request `200 ok`.
    async fn serve(chain_file: &std::path::Path, key_file: &std::path::Path) -> u16 {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let chain: Vec<CertificateDer<'static>> =
            rustls_pemfile::certs(&mut std::fs::read(chain_file).unwrap().as_slice())
                .collect::<Result<_, _>>()
                .unwrap();
        let key = rustls_pemfile::private_key(&mut std::fs::read(key_file).unwrap().as_slice())
            .unwrap()
            .unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let mut buffer = [0u8; 2048];
                    let _ = tls.read(&mut buffer).await;
                    let _ = tls
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                        )
                        .await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        port
    }

    fn internal_ca(dir: &std::path::Path, sans: &[&str]) -> String {
        let sans: Vec<String> = sans.iter().map(|s| s.to_string()).collect();
        ah_rest_server::tls_internal::ensure_internal_tls(dir, &sans)
            .unwrap()
            .root_fingerprint
    }

    // The verifier is exercised through real TLS handshakes: what is checked
    // is what rustls does with the chain a server presents, not a stub of it.

    #[tokio::test]
    async fn the_pinned_root_in_the_chain_verifies_the_server_for_its_ip_and_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let fingerprint = internal_ca(tmp.path(), &["127.0.0.1"]);
        let port = serve(
            &tmp.path().join("server-chain.crt"),
            &tmp.path().join("server.key"),
        )
        .await;
        let trust = PinnedTrust::new(&fingerprint).unwrap();
        let client = trust.http_client(std::time::Duration::from_secs(10)).unwrap();
        let response = client.get(format!("https://127.0.0.1:{port}/")).send().await.unwrap();
        assert_eq!(response.text().await.unwrap(), "ok");
        let pem = trust.verified_root_pem().expect("the verified root is kept");
        assert_eq!(
            ah_rest_server::tls_internal::spki_sha256_hex_of_pem(pem.as_bytes()).unwrap(),
            fingerprint
        );
        assert_eq!(trust.refusal(), None);
    }

    #[tokio::test]
    async fn a_server_certificate_that_does_not_cover_the_address_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        // The right root, but a server certificate for another address.
        let fingerprint = internal_ca(tmp.path(), &["10.9.9.9"]);
        let port = serve(
            &tmp.path().join("server-chain.crt"),
            &tmp.path().join("server.key"),
        )
        .await;
        let trust = PinnedTrust::new(&fingerprint).unwrap();
        let client = trust.http_client(std::time::Duration::from_secs(10)).unwrap();
        assert!(client.get(format!("https://127.0.0.1:{port}/")).send().await.is_err());
        assert!(
            matches!(trust.refusal(), Some(Refusal::Unverifiable(_))),
            "{:?}",
            trust.refusal()
        );
        assert!(trust.verified_root_pem().is_none());
        let message = trust.refusal_message("127.0.0.1").unwrap();
        assert!(message.contains("Refusing to send the token"), "{message}");
    }

    #[tokio::test]
    async fn another_root_is_refused_and_the_system_roots_do_not_help() {
        let ours = tempfile::tempdir().unwrap();
        let theirs = tempfile::tempdir().unwrap();
        let pinned = internal_ca(ours.path(), &["127.0.0.1"]);
        let other = internal_ca(theirs.path(), &["127.0.0.1"]);
        assert_ne!(pinned, other);
        let port = serve(
            &theirs.path().join("server-chain.crt"),
            &theirs.path().join("server.key"),
        )
        .await;
        let trust = PinnedTrust::new(&pinned).unwrap();
        let client = trust.http_client(std::time::Duration::from_secs(10)).unwrap();
        assert!(client.get(format!("https://127.0.0.1:{port}/")).send().await.is_err());
        assert_eq!(trust.refusal(), Some(Refusal::NoPinnedCertificate));
        assert!(trust.refusal_message("127.0.0.1").unwrap().contains(&pinned));
    }
}
