// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-guest second-stage pickup client (BI5 — Cloud-VM-Bootstrap-Wire §5).
//!
//! When the first-boot carrier holds a [`SecondStageDescriptor`] rather
//! than a full [`BootstrapPayload`] (the cloud's user-data ceiling was
//! too tight for the in-band shape), the in-guest bootstrap script
//! invokes [`fetch_bootstrap_payload`] to redeem the pickup token
//! against the AH server's `POST /api/v1/executors/bootstrap-pickup/{vm_id}`
//! endpoint.
//!
//! The client:
//!
//! 1. Validates `pickup_token_expires_at` is in the future (or, if the
//!    descriptor's expiry is unparseable, fails fast — an in-VM clock
//!    skew large enough to misread an ISO-8601 timestamp is itself a
//!    failure mode that should not silently send the bearer token).
//! 2. Pins the server's TLS leaf certificate to
//!    `server_tls_pin_sha256` BEFORE sending any headers. The custom
//!    [`PinnedCertVerifier`] rejects the handshake if the leaf's
//!    SHA-256 thumbprint does not match, or if the peer's handshake
//!    signature does not verify against that leaf's public key (the
//!    leaf is public; only its private key authenticates the server) —
//!    `Authorization: Bearer` is therefore never written on a
//!    mismatched connection.
//! 3. POSTs to `pickup_url` with the bearer token; the AH server
//!    responds with the full [`BootstrapPayload`] JSON document on
//!    success.
//! 4. Re-validates the returned payload: `schema_version` matches and
//!    `vm_id` is non-empty. The caller is then expected to write the
//!    payload to the service-owned canonical bootstrap path as if it had
//!    arrived in-band.
//!
//! Errors are flat and intentionally human-readable — the in-guest
//! systemd unit captures `Display` for the journal.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use rustls::DigitallySignedStruct;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{BootstrapPayload, SCHEMA_VERSION, SecondStageDescriptor};

/// HTTP timeout for the whole pickup request — generous enough for a
/// cold-start AH server but bounded so a wedged pickup does not stall
/// boot indefinitely.
const PICKUP_TIMEOUT: Duration = Duration::from_secs(30);

/// Errors the second-stage pickup client can return.
///
/// The `Display` form is the user-facing string the bootstrap unit
/// puts on stderr; the BI5 tests assert on the `"tls pin mismatch"`
/// fragment in particular.
#[derive(Debug, Error)]
pub enum PickupError {
    /// `pickup_token_expires_at` is in the past relative to the
    /// in-guest clock.
    #[error("pickup token expired at {expires_at}")]
    TokenExpired {
        /// The descriptor's `pickup_token_expires_at` value, as
        /// supplied by the daemon.
        expires_at: String,
    },
    /// `pickup_token_expires_at` is not a parseable ISO-8601 timestamp.
    #[error("pickup_token_expires_at is not a valid ISO-8601 timestamp: {raw}")]
    InvalidExpiry {
        /// The descriptor's `pickup_token_expires_at` value.
        raw: String,
    },
    /// `server_tls_pin_sha256` is not a valid 32-byte hex string.
    #[error("server_tls_pin_sha256 is not a valid 32-byte hex string: {raw}")]
    InvalidPin {
        /// The descriptor's `server_tls_pin_sha256` value.
        raw: String,
    },
    /// The presented server cert's SHA-256 thumbprint did not match
    /// the descriptor's pin.
    ///
    /// The wording `tls pin mismatch` is part of the BI5 verification
    /// contract — tests grep for this substring on stderr.
    #[error("tls pin mismatch")]
    TlsPinMismatch,
    /// `pickup_url` failed to parse as an HTTPS URL.
    #[error("pickup_url is not a valid https:// URL: {url}")]
    InvalidUrl {
        /// The descriptor's `pickup_url` value.
        url: String,
    },
    /// Network / transport error from `reqwest`.
    #[error("transport error: {0}")]
    Transport(String),
    /// Server returned a non-200 status.
    #[error("server returned HTTP {status}: {body}")]
    HttpStatus {
        /// HTTP status code.
        status: u16,
        /// Truncated response body for diagnosis.
        body: String,
    },
    /// Returned payload failed JSON parse or structural validation.
    #[error("returned payload is malformed: {0}")]
    MalformedPayload(String),
    /// The HTTP client could not be built (rustls config error).
    #[error("client build error: {0}")]
    Build(String),
}

impl PickupError {
    /// Map a `reqwest` error to a [`PickupError`].
    ///
    /// A `reqwest` error whose source string mentions our
    /// [`PinnedCertVerifier`]'s rejection reason is mapped to
    /// [`PickupError::TlsPinMismatch`] so the test contract holds even
    /// when the underlying TLS error type changes between rustls
    /// versions.
    fn from_reqwest(err: reqwest::Error) -> Self {
        let s = format!("{err:?}");
        if s.contains("tls pin mismatch") || s.contains("TlsPinMismatch") {
            return Self::TlsPinMismatch;
        }
        Self::Transport(err.to_string())
    }
}

/// rustls server-certificate verifier that accepts ONLY a leaf cert
/// whose SHA-256 thumbprint matches `pin`, presented by a peer that
/// proves possession of that cert's private key.
///
/// The verifier intentionally skips all webpki / hostname / time
/// checks — second-stage pickup ships its own TLS pin and the cloud-
/// staged AH server may legitimately present a self-signed cert. The
/// SHA-256 thumbprint is the sole trust anchor.
///
/// The leaf certificate itself is public, so the pin alone proves
/// nothing: the handshake signatures (TLS 1.2 `ServerKeyExchange`, TLS
/// 1.3 `CertificateVerify`) are verified against the pinned leaf's
/// public key, so a peer replaying the genuine certificate with its own
/// key pair is refused before the bearer token is sent
/// (`Cloud-VM-Bootstrap-Wire.md` §2, §5 Stage 2). See
/// <https://www.rfc-editor.org/rfc/rfc8446#section-4.4.3> and
/// <https://www.rfc-editor.org/rfc/rfc5246#section-7.4.3>.
#[derive(Debug)]
struct PinnedCertVerifier {
    /// SHA-256 of the expected leaf cert DER, 32 bytes.
    pin: [u8; 32],
    /// Supplies the signature algorithms the handshake signatures are
    /// verified with.
    provider: Arc<CryptoProvider>,
}

impl PinnedCertVerifier {
    fn new(pin: [u8; 32], provider: Arc<CryptoProvider>) -> Arc<Self> {
        Arc::new(Self { pin, provider })
    }

    fn algorithms(&self) -> &WebPkiSupportedAlgorithms {
        &self.provider.signature_verification_algorithms
    }
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if leaf_pin_bytes(end_entity.as_ref()) == self.pin {
            Ok(ServerCertVerified::assertion())
        } else {
            // The Display form propagates to the BI5 test's stderr
            // assertion via reqwest's error chain.
            Err(rustls::Error::General("tls pin mismatch".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        // `cert` is the leaf `verify_server_cert` already matched
        // against the pin; this proves the peer holds its key.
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

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        // Offer only the schemes the two methods above can verify.
        self.algorithms().supported_schemes()
    }
}

/// SHA-256 of a leaf certificate's DER encoding: what
/// `server_tls_pin_sha256` pins (`Cloud-VM-Bootstrap-Wire.md` §2/§5).
fn leaf_pin_bytes(cert_der: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(cert_der);
    hasher.finalize().into()
}

/// The `server_tls_pin_sha256` value for a server leaf certificate (DER):
/// the lowercase hex SHA-256 of the whole certificate, exactly what the
/// in-guest verifier compares the presented certificate against
/// (`Cloud-VM-Bootstrap-Wire.md` §2/§5). The server derives the pin it hands
/// a guest with this function, so the two sides cannot disagree on what is
/// hashed.
pub fn tls_leaf_pin_sha256(cert_der: &[u8]) -> String {
    hex::encode(leaf_pin_bytes(cert_der))
}

/// Parse the pin hex into 32 raw bytes. Returns
/// [`PickupError::InvalidPin`] when the input is not 64 lowercase hex
/// chars (descriptor format pinned by `Cloud-VM-Bootstrap-Wire.md §5`).
fn decode_pin(raw: &str) -> Result<[u8; 32], PickupError> {
    let bytes = hex::decode(raw.trim()).map_err(|_| PickupError::InvalidPin {
        raw: raw.to_string(),
    })?;
    let arr: [u8; 32] = bytes.try_into().map_err(|_| PickupError::InvalidPin {
        raw: raw.to_string(),
    })?;
    Ok(arr)
}

/// Reject expiries strictly in the past relative to `now`. Equal
/// timestamps are also rejected — there is no honest reason to send a
/// token that's already at its boundary, and short-clock-skew sites
/// would otherwise occasionally redeem an already-expired token.
fn check_expiry(raw: &str, now: DateTime<Utc>) -> Result<(), PickupError> {
    let parsed =
        DateTime::parse_from_rfc3339(raw.trim()).map_err(|_| PickupError::InvalidExpiry {
            raw: raw.to_string(),
        })?;
    if parsed.with_timezone(&Utc) <= now {
        return Err(PickupError::TokenExpired {
            expires_at: raw.to_string(),
        });
    }
    Ok(())
}

/// Validate the returned payload's structural integrity. The
/// server-side endpoint stages the payload bytes verbatim; we still
/// validate before handing it on to the rest of the bootstrap pipeline.
fn validate_payload(payload: &BootstrapPayload) -> Result<(), PickupError> {
    if payload.schema_version != SCHEMA_VERSION {
        return Err(PickupError::MalformedPayload(format!(
            "unknown schema_version {} (supported: {})",
            payload.schema_version, SCHEMA_VERSION
        )));
    }
    if payload.vm_id.trim().is_empty() {
        return Err(PickupError::MalformedPayload("vm_id is empty".to_string()));
    }
    if payload.org_id.trim().is_empty() {
        return Err(PickupError::MalformedPayload("org_id is empty".to_string()));
    }
    if payload.project_id.trim().is_empty() {
        return Err(PickupError::MalformedPayload(
            "project_id is empty".to_string(),
        ));
    }
    Ok(())
}

/// Build a `reqwest::Client` whose TLS stack uses [`PinnedCertVerifier`].
fn build_pinned_client(pin: [u8; 32]) -> Result<reqwest::Client, PickupError> {
    // We install the default crypto provider here. The lib's
    // `forbid(unsafe_code)` is fine: this is a CryptoProvider install,
    // safe Rust. The `_ = …` swallows the "already installed" error
    // that happens when reqwest / quinn / another sibling install ran
    // first in the same process.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let tls = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(PinnedCertVerifier::new(
            pin,
            Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
        ))
        .with_no_client_auth();

    reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .timeout(PICKUP_TIMEOUT)
        .build()
        .map_err(|e| PickupError::Build(e.to_string()))
}

/// Fetch the full [`BootstrapPayload`] from the AH server's
/// `bootstrap-pickup` endpoint, using the credentials and TLS pin
/// from the first-stage [`SecondStageDescriptor`].
///
/// The `now` parameter is injected so tests can drive the expiry gate
/// deterministically; production callers pass [`Utc::now`].
pub async fn fetch_bootstrap_payload(
    descriptor: &SecondStageDescriptor,
    now: DateTime<Utc>,
) -> Result<BootstrapPayload, PickupError> {
    // 1. Reject obviously-malformed descriptors up front.
    check_expiry(&descriptor.pickup_token_expires_at, now)?;
    let pin = decode_pin(&descriptor.server_tls_pin_sha256)?;
    let parsed_url =
        url::Url::parse(&descriptor.pickup_url).map_err(|_| PickupError::InvalidUrl {
            url: descriptor.pickup_url.clone(),
        })?;
    if parsed_url.scheme() != "https" {
        return Err(PickupError::InvalidUrl {
            url: descriptor.pickup_url.clone(),
        });
    }

    // 2. Open the TLS connection with the pinned verifier in place,
    //    then POST the bearer token.
    let client = build_pinned_client(pin)?;
    let response = client
        .post(parsed_url)
        .bearer_auth(&descriptor.pickup_token)
        .send()
        .await
        .map_err(PickupError::from_reqwest)?;

    let status = response.status();
    if !status.is_success() {
        // Read the body for diagnosis; clamp to a sane size so a
        // malicious server can't blow the journal up.
        let body = response.text().await.unwrap_or_default();
        let clamped: String = body.chars().take(512).collect();
        return Err(PickupError::HttpStatus {
            status: status.as_u16(),
            body: clamped,
        });
    }

    // 3. Parse + validate the returned payload.
    let bytes = response.bytes().await.map_err(PickupError::from_reqwest)?;
    let payload: BootstrapPayload =
        serde_json::from_slice(&bytes).map_err(|e| PickupError::MalformedPayload(e.to_string()))?;
    validate_payload(&payload)?;
    Ok(payload)
}

/// Detect whether `bytes` is a serialized [`SecondStageDescriptor`].
///
/// The carrier-side reader peeks at the JSON's `method` field — a
/// full [`BootstrapPayload`] does not contain a top-level `method`,
/// while a descriptor's `method` is always
/// [`crate::SECOND_STAGE_METHOD`].
pub fn parse_second_stage(bytes: &[u8]) -> Option<SecondStageDescriptor> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let method = value.get("method")?.as_str()?;
    if method != crate::SECOND_STAGE_METHOD {
        return None;
    }
    serde_json::from_value(value).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SECOND_STAGE_METHOD;

    fn descriptor(expires_at: &str, pin: &str) -> SecondStageDescriptor {
        SecondStageDescriptor::new(
            "https://ap.example.com/api/v1/executors/bootstrap-pickup/vm-1",
            "eyJ.pickup.token",
            expires_at,
            pin,
        )
    }

    #[test]
    fn detect_descriptor_via_method_field() {
        let d = descriptor("2030-01-01T00:00:00Z", &"00".repeat(32));
        let bytes = d.to_json_bytes().unwrap();
        let parsed = parse_second_stage(&bytes).expect("detect");
        assert_eq!(parsed.method, SECOND_STAGE_METHOD);
        assert_eq!(parsed.pickup_url, d.pickup_url);
    }

    #[test]
    fn detect_returns_none_for_bootstrap_payload() {
        // A normal payload has no top-level `method` of value
        // "second_stage" — it has `enrollment.method` which is a
        // nested field, so the top-level detector returns None.
        use crate::{BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod};
        let payload = BootstrapPayload::new(
            "vm-1",
            "tenant",
            "project",
            CreatorCredential {
                ssh_authorized_key: "ssh-ed25519 X".to_string(),
                ssh_from_cidrs: vec![],
                ssh_user: "ah".to_string(),
                purpose: "test".to_string(),
            },
            EnrollmentDetails {
                server_url: "https://ap.example.com".to_string(),
                fleet_url: None,
                server_spiffe_id: "spiffe://x/ah/serve".to_string(),
                server_tls_pin_sha256: "deadbeef".to_string(),
                method: EnrollmentMethod::JwtToken,
                token: Some("t".to_string()),
                token_jti: None,
                token_expires_at: None,
                iid_attestor: None,
                feature_set_hint: vec![],
            },
        );
        let bytes = payload.to_json_bytes().unwrap();
        assert!(parse_second_stage(&bytes).is_none());
    }

    #[test]
    fn check_expiry_rejects_past() {
        let now = Utc::now();
        let err = check_expiry("2000-01-01T00:00:00Z", now).expect_err("past expiry must reject");
        assert!(matches!(err, PickupError::TokenExpired { .. }));
    }

    #[test]
    fn check_expiry_accepts_future() {
        let now = Utc::now();
        check_expiry("2099-01-01T00:00:00Z", now).expect("future expiry must pass");
    }

    #[test]
    fn check_expiry_rejects_malformed() {
        let now = Utc::now();
        let err = check_expiry("not-a-date", now).expect_err("must reject");
        assert!(matches!(err, PickupError::InvalidExpiry { .. }));
    }

    #[test]
    fn decode_pin_accepts_64_hex_chars() {
        let pin = decode_pin(&"ab".repeat(32)).expect("decode");
        assert_eq!(pin[0], 0xab);
    }

    #[test]
    fn decode_pin_rejects_wrong_length() {
        let err = decode_pin("dead").expect_err("must reject");
        assert!(matches!(err, PickupError::InvalidPin { .. }));
    }
}
