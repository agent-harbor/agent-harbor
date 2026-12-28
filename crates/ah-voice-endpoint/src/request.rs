// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Signed endpoint requests (`specs/Voice-Apps.md` § "Pairing and signed
//! requests", step 6; `specs/REST-Service/API.md` "Voice endpoints").
//!
//! Every request an endpoint makes carries four headers: [`HEADER_ENDPOINT`]
//! (its public key while it asks to pair, its pairing id while it asks about
//! its pairing, else its endpoint id), [`HEADER_TIMESTAMP`] (RFC 3339), [`HEADER_NONCE`] and
//! [`HEADER_SIGNATURE`] (base64url Ed25519). The signature is
//! [`ah_vault_crypto::sign::ProvenanceSigner::sign_context`] under [`LABEL`]
//! over the method, the path and query, the timestamp, the nonce and the
//! SHA-256 of the body, each length-prefixed.
//!
//! The hub refuses a request whose timestamp is more than [`MAX_SKEW`] from
//! its clock, whose signature does not verify under the pinned key, or whose
//! nonce it saw within the window ([`NonceWindow`]). An unknown or unpaired
//! key is the caller's lookup to refuse: this module verifies against the key
//! it is given.

use std::collections::{HashMap, VecDeque};

use ah_vault_crypto::sign::{ProvenanceSigner, ProvenanceVerifier};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use sha2::{Digest, Sha256};

use crate::{b64, b64_fixed, random_bytes};

/// The signature label that separates endpoint requests from every other
/// context signature.
pub const LABEL: &[u8] = b"AH/voice-endpoint/request/v1";

/// The endpoint (or pairing) the request is from.
pub const HEADER_ENDPOINT: &str = "x-ah-endpoint";
/// When it was signed, RFC 3339.
pub const HEADER_TIMESTAMP: &str = "x-ah-timestamp";
/// A fresh random value, never reused within the window.
pub const HEADER_NONCE: &str = "x-ah-nonce";
/// The base64url Ed25519 signature.
pub const HEADER_SIGNATURE: &str = "x-ah-signature";

/// How far a request's timestamp may be from the hub's clock.
pub const MAX_SKEW: Duration = Duration::seconds(60);

/// The longest nonce accepted, in characters.
const MAX_NONCE_LEN: usize = 128;

/// The four signature headers of one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedHeaders {
    pub endpoint: String,
    pub timestamp: String,
    pub nonce: String,
    pub signature: String,
}

impl SignedHeaders {
    /// The headers as `(name, value)` pairs, to add to an HTTP request.
    pub fn pairs(&self) -> [(&'static str, &str); 4] {
        [
            (HEADER_ENDPOINT, &self.endpoint),
            (HEADER_TIMESTAMP, &self.timestamp),
            (HEADER_NONCE, &self.nonce),
            (HEADER_SIGNATURE, &self.signature),
        ]
    }

    /// What can be refused without knowing the signer's key: headers that
    /// cannot be read ([`RequestRefusal::Malformed`]), then a timestamp out of
    /// the window ([`RequestRefusal::Stale`]). The hub checks this before it
    /// looks anything up. Returns the request's timestamp and signature.
    pub fn check(&self, now: DateTime<Utc>) -> Result<(DateTime<Utc>, [u8; 64]), RequestRefusal> {
        if self.nonce.is_empty() || self.nonce.len() > MAX_NONCE_LEN || self.endpoint.is_empty() {
            return Err(RequestRefusal::Malformed);
        }
        let at = DateTime::parse_from_rfc3339(&self.timestamp)
            .map_err(|_| RequestRefusal::Malformed)?
            .with_timezone(&Utc);
        let signature = b64_fixed::<64>(&self.signature).ok_or(RequestRefusal::Malformed)?;
        if (now - at).abs() > MAX_SKEW {
            return Err(RequestRefusal::Stale);
        }
        Ok((at, signature))
    }
}

/// Why a signed request is refused. The hub answers each with `401` and its
/// [`code`](Self::code).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RequestRefusal {
    #[error("a signature header is missing or malformed")]
    Malformed,
    #[error("the timestamp is more than 60 s from the hub's clock")]
    Stale,
    #[error("the signature does not verify")]
    BadSignature,
    #[error("the nonce was already used")]
    Replayed,
    #[error("this endpoint is not paired with the hub")]
    Unpaired,
}

impl RequestRefusal {
    /// The reason as the endpoint reads it (Voice-Apps.md § "Pairing and
    /// signed requests", "Why a signed request was refused"). Only
    /// `not_paired` tells an endpoint to pair again.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::Stale => "stale",
            Self::BadSignature => "bad_signature",
            Self::Replayed => "replayed",
            Self::Unpaired => "not_paired",
        }
    }
}

/// The signed bytes of a request: every field length-prefixed, so no two
/// requests share them.
fn context(
    endpoint: &str,
    method: &str,
    path_and_query: &str,
    timestamp: &str,
    nonce: &str,
    body: &[u8],
) -> Vec<u8> {
    let body_hash = Sha256::digest(body);
    let mut out = Vec::new();
    for field in [
        endpoint.as_bytes(),
        method.to_ascii_uppercase().as_bytes(),
        path_and_query.as_bytes(),
        timestamp.as_bytes(),
        nonce.as_bytes(),
        &body_hash[..],
    ] {
        out.extend_from_slice(&(field.len() as u64).to_be_bytes());
        out.extend_from_slice(field);
    }
    out
}

/// Sign a request as `endpoint` at `now`, with a fresh nonce.
pub fn sign(
    signer: &ProvenanceSigner,
    endpoint: &str,
    method: &str,
    path_and_query: &str,
    body: &[u8],
    now: DateTime<Utc>,
) -> SignedHeaders {
    let timestamp = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let nonce = b64(&random_bytes::<16>());
    let signature = signer.sign_context(
        LABEL,
        &context(endpoint, method, path_and_query, &timestamp, &nonce, body),
    );
    SignedHeaders {
        endpoint: endpoint.to_string(),
        timestamp,
        nonce,
        signature: b64(&signature),
    }
}

/// Verify a request's timestamp and signature under `key`; the caller then
/// records the nonce in its [`NonceWindow`]. Returns the request's timestamp.
pub fn verify(
    key: &ProvenanceVerifier,
    headers: &SignedHeaders,
    method: &str,
    path_and_query: &str,
    body: &[u8],
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>, RequestRefusal> {
    let (at, signature) = headers.check(now)?;
    let signed = context(
        &headers.endpoint,
        method,
        path_and_query,
        &headers.timestamp,
        &headers.nonce,
        body,
    );
    key.verify_context(LABEL, &signed, &signature)
        .map_err(|_| RequestRefusal::BadSignature)?;
    Ok(at)
}

/// The nonces seen within the clock window, per endpoint. A nonce is
/// remembered until its request's timestamp leaves the window, after which
/// the timestamp check alone refuses a replay. The window holds at most
/// `capacity` nonces per endpoint; past that the endpoint's requests are
/// refused as replays until old ones expire, so a flood cannot grow it.
#[derive(Debug)]
pub struct NonceWindow {
    capacity: usize,
    seen: HashMap<String, VecDeque<(DateTime<Utc>, String)>>,
}

impl NonceWindow {
    /// A window remembering at most `capacity` nonces per endpoint.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            seen: HashMap::new(),
        }
    }

    /// Record `nonce` for `endpoint`, signed at `at`; refuse it if it was
    /// seen within the window. `now` drops the nonces whose requests left it.
    pub fn check_and_record(
        &mut self,
        endpoint: &str,
        nonce: &str,
        at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<(), RequestRefusal> {
        let entries = self.seen.entry(endpoint.to_string()).or_default();
        entries.retain(|(t, _)| (now - *t).abs() <= MAX_SKEW);
        if entries.iter().any(|(_, n)| n == nonce) || entries.len() >= self.capacity {
            return Err(RequestRefusal::Replayed);
        }
        entries.push_back((at, nonce.to_string()));
        Ok(())
    }

    /// Whether `endpoint` used `nonce` within the window.
    pub fn holds(&self, endpoint: &str, nonce: &str) -> bool {
        self.seen
            .get(endpoint)
            .is_some_and(|entries| entries.iter().any(|(_, n)| n == nonce))
    }

    /// Forget an endpoint (when it is unpaired).
    pub fn forget(&mut self, endpoint: &str) {
        self.seen.remove(endpoint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-12T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn a_signed_request_verifies() {
        let k = ProvenanceSigner::generate();
        let h = sign(
            &k,
            "ep-1",
            "GET",
            "/api/v1/voice/endpoints/pairings/p-1",
            b"",
            now(),
        );
        assert_eq!(
            verify(
                &k.verifying_key(),
                &h,
                "get",
                "/api/v1/voice/endpoints/pairings/p-1",
                b"",
                now()
            ),
            Ok(now())
        );
    }

    /// A known vector shared with the WebUI's end-to-end endpoint helper
    /// (`webui/e2e-tests/test-helpers/voice-endpoint-vector.check.ts` pins the
    /// same numbers for `requestSignature`): a home screen and the hub must
    /// agree byte for byte. Ed25519 is deterministic, so one key and one
    /// message give one signature; the vector was computed with RFC 8032's
    /// reference code after it reproduced the RFC's own test vectors.
    #[test]
    fn a_known_vector_signs_byte_for_byte() {
        // The seed is the bytes 1 to 32; the nonce the bytes 0 to 15.
        let seed: [u8; 32] = std::array::from_fn(|i| i as u8 + 1);
        let signer = ProvenanceSigner::from_seed(seed);
        let endpoint = b64(&signer.verifying_key().to_bytes());
        assert_eq!(endpoint, "ebVWLo_mVPlAeLES6KmLp5AfhTrmlb7X4OORC60ElmQ");
        let nonce_bytes: [u8; 16] = std::array::from_fn(|i| i as u8);
        let nonce = b64(&nonce_bytes);
        assert_eq!(nonce, "AAECAwQFBgcICQoLDA0ODw");
        let at = DateTime::parse_from_rfc3339("2026-12-25T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        // `sign` writes the timestamp as JavaScript's `toISOString` does.
        let timestamp = sign(&signer, &endpoint, "POST", "/a", b"", at).timestamp;
        assert_eq!(timestamp, "2026-12-25T10:00:00.000Z");
        let path = "/api/v1/voice/endpoints/pairings";
        let body = br#"{"deviceName":"Kitchen speaker"}"#;
        let signed = context(&endpoint, "POST", path, &timestamp, &nonce, body);
        assert_eq!(
            hex::encode(Sha256::digest(&signed)),
            "d3bfc18e4e550f687ccc74a2130bcd90f680ccac22917c5595668596588ea784"
        );
        let signature = b64(&signer.sign_context(LABEL, &signed));
        assert_eq!(
            signature,
            "tODGE0Xz0miO85fP3IPWmgs_QeaAd3Lh2ThBtSuFNgaNnrJsxu4nUX5_bt51qfRoi9puJ8FP57m_6iZJnJztCQ"
        );
        // The hub's check takes it, as it would from the WebUI helper.
        let headers = SignedHeaders {
            endpoint,
            timestamp,
            nonce,
            signature,
        };
        assert_eq!(
            verify(&signer.verifying_key(), &headers, "POST", path, body, at),
            Ok(at)
        );
    }

    #[test]
    fn any_change_breaks_the_signature() {
        let k = ProvenanceSigner::generate();
        let v = k.verifying_key();
        let h = sign(&k, "ep-1", "POST", "/a?x=1", b"body", now());
        assert_eq!(
            verify(&v, &h, "PUT", "/a?x=1", b"body", now()),
            Err(RequestRefusal::BadSignature)
        );
        assert_eq!(
            verify(&v, &h, "POST", "/a?x=2", b"body", now()),
            Err(RequestRefusal::BadSignature)
        );
        assert_eq!(
            verify(&v, &h, "POST", "/a?x=1", b"bodY", now()),
            Err(RequestRefusal::BadSignature)
        );
        let other = SignedHeaders {
            endpoint: "ep-2".into(),
            ..h.clone()
        };
        assert_eq!(
            verify(&v, &other, "POST", "/a?x=1", b"body", now()),
            Err(RequestRefusal::BadSignature)
        );
        let renonced = SignedHeaders {
            nonce: "other".into(),
            ..h.clone()
        };
        assert_eq!(
            verify(&v, &renonced, "POST", "/a?x=1", b"body", now()),
            Err(RequestRefusal::BadSignature)
        );
        let wrong_key = ProvenanceSigner::generate().verifying_key();
        assert_eq!(
            verify(&wrong_key, &h, "POST", "/a?x=1", b"body", now()),
            Err(RequestRefusal::BadSignature)
        );
    }

    #[test]
    fn the_clock_window_is_sixty_seconds() {
        let k = ProvenanceSigner::generate();
        let v = k.verifying_key();
        let h = sign(&k, "ep-1", "GET", "/a", b"", now());
        assert!(verify(&v, &h, "GET", "/a", b"", now() + Duration::seconds(60)).is_ok());
        assert!(verify(&v, &h, "GET", "/a", b"", now() - Duration::seconds(60)).is_ok());
        assert_eq!(
            verify(&v, &h, "GET", "/a", b"", now() + Duration::seconds(61)),
            Err(RequestRefusal::Stale)
        );
        assert_eq!(
            verify(&v, &h, "GET", "/a", b"", now() - Duration::seconds(61)),
            Err(RequestRefusal::Stale)
        );
    }

    #[test]
    fn malformed_headers_are_refused() {
        let k = ProvenanceSigner::generate();
        let v = k.verifying_key();
        let h = sign(&k, "ep-1", "GET", "/a", b"", now());
        for bad in [
            SignedHeaders {
                timestamp: "yesterday".into(),
                ..h.clone()
            },
            SignedHeaders {
                signature: "!!".into(),
                ..h.clone()
            },
            SignedHeaders {
                nonce: String::new(),
                ..h.clone()
            },
            SignedHeaders {
                nonce: "n".repeat(129),
                ..h.clone()
            },
            SignedHeaders {
                endpoint: String::new(),
                ..h.clone()
            },
        ] {
            assert_eq!(
                verify(&v, &bad, "GET", "/a", b"", now()),
                Err(RequestRefusal::Malformed)
            );
        }
    }

    #[test]
    fn a_nonce_is_accepted_once_within_the_window() {
        let mut w = NonceWindow::new(100);
        assert!(w.check_and_record("ep-1", "n1", now(), now()).is_ok());
        assert_eq!(
            w.check_and_record("ep-1", "n1", now(), now()),
            Err(RequestRefusal::Replayed)
        );
        // Another endpoint's nonces are its own.
        assert!(w.check_and_record("ep-2", "n1", now(), now()).is_ok());
        // Once the first request left the window, its nonce is forgotten (its
        // timestamp alone now refuses a replay).
        assert!(
            w.check_and_record(
                "ep-1",
                "n1",
                now() + Duration::seconds(61),
                now() + Duration::seconds(61)
            )
            .is_ok()
        );
    }

    #[test]
    fn the_window_is_bounded() {
        let mut w = NonceWindow::new(2);
        assert!(w.check_and_record("ep-1", "a", now(), now()).is_ok());
        assert!(w.check_and_record("ep-1", "b", now(), now()).is_ok());
        assert_eq!(
            w.check_and_record("ep-1", "c", now(), now()),
            Err(RequestRefusal::Replayed)
        );
        w.forget("ep-1");
        assert!(w.check_and_record("ep-1", "c", now(), now()).is_ok());
    }
}
