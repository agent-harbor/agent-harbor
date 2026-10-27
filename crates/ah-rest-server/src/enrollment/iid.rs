// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud-native instance-identity-document (IID) validation (M13).
//!
//! For M13's "implement the dispatcher + at least one IID method
//! end-to-end" scope, we ship the AWS path here and stub the rest.
//!
//! # AWS IID wire shape (M13 simplified form)
//!
//! Real AWS instance-identity-documents are PKCS7-signed by an
//! AWS-managed signing cert; implementing the full PKCS7 path requires
//! pulling in `openssl` or a heavyweight ASN.1 crate. For M13 the wire
//! shape we accept is a structurally-equivalent **detached-signature**
//! JSON:
//!
//! ```json
//! {
//!   "document": "<base64 JSON {\"instanceId\":\"i-…\",\"region\":\"…\",\"accountId\":\"…\"}>",
//!   "signature": "<base64 Ed25519 signature over the *raw* document bytes>",
//!   "key_id":    "<hex thumbprint identifying which trusted signer>"
//! }
//! ```
//!
//! The Ed25519 verifying keys live in [`AwsIidVerifier`], keyed by
//! their `key_id` (hex SHA-256 of the SPKI bytes). Tests inject a
//! synthetic key via [`AwsIidVerifier::add_trusted_key`]; a future
//! milestone will load the production AWS-region signing certs at
//! startup and switch the wire shape to real PKCS7 detached
//! signatures. The current shape lets us verify the
//! `enroll_aws_iid_validates_against_signing_keys` test end-to-end
//! without dragging in PKCS7 dependencies.

use std::collections::HashMap;
use std::sync::RwLock;

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Decoded fields the IID asserts about the instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AwsIidDocument {
    #[serde(rename = "instanceId")]
    pub instance_id: String,
    pub region: String,
    #[serde(rename = "accountId")]
    pub account_id: String,
    /// Tenant identifier the caller is requesting enrollment under.
    /// Bound into the document by the provisioner so the server can
    /// scope the issued SVID without trusting the request's
    /// outer body alone.
    #[serde(rename = "tenantId")]
    pub org_id: String,
    /// Optional project identifier.
    #[serde(rename = "projectId", skip_serializing_if = "Option::is_none", default)]
    pub project_id: Option<String>,
    /// Real AWS instance-identity-documents carry a `pendingTime`
    /// (RFC-3339 in production; a unix timestamp here) marking when the
    /// instance entered the pending state. We treat it as the
    /// document's freshness anchor: a signed IID older than
    /// [`IID_FRESHNESS_WINDOW_SECS`] is rejected so a captured document
    /// can't be replayed indefinitely. The AWS IID has no `jti`, so
    /// single-use is enforced via a document-hash uniqueness key (see
    /// [`aws_iid_uniqueness_key`]).
    #[serde(rename = "pendingTime", default)]
    pub pending_time: Option<i64>,
}

/// JSON shape the daemon POSTs in the `proof` field for `method=iid_aws`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AwsIidProof {
    /// Base64-encoded JSON of [`AwsIidDocument`].
    pub document: String,
    /// Base64-encoded Ed25519 signature over the raw document bytes.
    pub signature: String,
    /// Hex SHA-256 of the signer's SPKI; index into the
    /// [`AwsIidVerifier`] trusted-key table.
    pub key_id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum AwsIidError {
    #[error("malformed iid proof: {0}")]
    Malformed(String),
    #[error("untrusted signer key_id={0}")]
    UntrustedSigner(String),
    #[error("signature verification failed")]
    BadSignature,
}

// ===========================================================================
// Replay / freshness binding (shared across every IID + workload path)
// ===========================================================================

/// Maximum age, in seconds, of a signed IID / workload-identity proof.
///
/// A proof whose freshness anchor (`iat` for JWT-style tokens,
/// `pendingTime` for the AWS IID) is older than this is rejected so a
/// captured attestation can't be replayed indefinitely. Five minutes
/// gives ample headroom for provisioner→server clock skew and network
/// latency while keeping the replay window tight.
pub const IID_FRESHNESS_WINDOW_SECS: i64 = 5 * 60;

/// Allowed clock skew, in seconds, for `iat` values that sit slightly in
/// the future relative to the verifying server's wall clock.
pub const IID_FRESHNESS_SKEW_SECS: i64 = 30;

/// JWT-style freshness + replay claims carried by the GCP/Azure metadata
/// tokens and the OCI/K8s/Nomad workload-identity tokens.
///
/// In production these are standard registered JWT claims; the
/// simplified detached-signature wire shape inlines them into the signed
/// document so the same freshness window + single-use binding applies
/// regardless of which transport carries them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JwtFreshnessClaims {
    /// Issued-at (unix seconds). Anchors the freshness window.
    #[serde(default)]
    pub iat: Option<i64>,
    /// Expiry (unix seconds). A token past its `exp` is rejected.
    #[serde(default)]
    pub exp: Option<i64>,
    /// JWT id — the single-use replay key when present.
    #[serde(default)]
    pub jti: Option<String>,
    /// Subject (workload identity). Used as a fallback uniqueness
    /// component when no `jti` is supplied.
    #[serde(default)]
    pub sub: Option<String>,
    /// Audience. When present, must equal the AH enrollment audience.
    #[serde(default)]
    pub aud: Option<String>,
}

/// The audience an AH enrollment proof's `aud` claim must carry (when it
/// carries one at all). Mirrors the bootstrap-token issuer's audience.
pub const AH_ENROLLMENT_AUDIENCE: &str = "ah-enrollment";

/// Why a freshness/replay check rejected a proof. The REST handler maps
/// each variant to the spec's wire error (`401 token_expired` for stale
/// proofs, `400 invalid_proof` for missing freshness fields, `401
/// invalid_token` for an audience mismatch).
#[derive(Debug, thiserror::Error)]
pub enum FreshnessError {
    /// The proof carried no usable freshness anchor (no `iat` /
    /// `pendingTime`). We fail closed rather than issue an SVID off an
    /// unbounded document.
    #[error("proof is missing a freshness field ({0})")]
    MissingFreshness(&'static str),
    /// The proof's freshness anchor is older than the allowed window, or
    /// its `exp` is in the past.
    #[error("proof is stale or expired")]
    Stale,
    /// The proof's `aud` claim did not match the AH enrollment audience.
    #[error("proof audience mismatch")]
    AudienceMismatch,
}

impl JwtFreshnessClaims {
    /// Validate `exp` (must be in the future), the freshness window on
    /// `iat` (must be present and within [`IID_FRESHNESS_WINDOW_SECS`]
    /// of `now_unix`, allowing [`IID_FRESHNESS_SKEW_SECS`] of forward
    /// skew), and `aud` (must equal [`AH_ENROLLMENT_AUDIENCE`] when
    /// present). Fails closed.
    pub fn check_fresh(&self, now_unix: i64) -> Result<(), FreshnessError> {
        if let Some(aud) = &self.aud {
            if aud != AH_ENROLLMENT_AUDIENCE {
                return Err(FreshnessError::AudienceMismatch);
            }
        }
        if let Some(exp) = self.exp {
            if exp < now_unix {
                return Err(FreshnessError::Stale);
            }
        }
        let iat = self.iat.ok_or(FreshnessError::MissingFreshness("iat"))?;
        if iat > now_unix + IID_FRESHNESS_SKEW_SECS {
            // Issued implausibly far in the future — reject.
            return Err(FreshnessError::Stale);
        }
        if now_unix - iat > IID_FRESHNESS_WINDOW_SECS {
            return Err(FreshnessError::Stale);
        }
        Ok(())
    }

    /// Deterministic single-use key for this proof. Prefers the explicit
    /// `jti`; otherwise derives a stable key from `sub` + `iat` + `aud`
    /// so the same token can only be redeemed once even without a `jti`.
    /// `document_bytes` is folded in as a last-resort uniqueness source
    /// so two distinct-but-claim-identical documents never collide.
    pub fn single_use_key(&self, document_bytes: &[u8]) -> String {
        if let Some(jti) = &self.jti {
            return format!("jwtjti:{jti}");
        }
        let mut hasher = Sha256::new();
        hasher.update(self.sub.as_deref().unwrap_or("").as_bytes());
        hasher.update(b"|");
        hasher.update(self.iat.unwrap_or(0).to_le_bytes());
        hasher.update(b"|");
        hasher.update(self.aud.as_deref().unwrap_or("").as_bytes());
        hasher.update(b"|");
        hasher.update(document_bytes);
        format!("jwtdoc:{}", hex_encode(&hasher.finalize()))
    }

    /// The `exp` to record in the jti store (so the row can be pruned).
    /// Falls back to `iat + window` when no explicit `exp` is present.
    pub fn store_exp(&self, now_unix: i64) -> i64 {
        self.exp
            .or_else(|| self.iat.map(|iat| iat + IID_FRESHNESS_WINDOW_SECS))
            .unwrap_or(now_unix + IID_FRESHNESS_WINDOW_SECS)
    }
}

/// Freshness check for the AWS IID, which has no `jti`/`exp` — only a
/// `pendingTime`. Rejects a document older than the freshness window (or
/// implausibly far in the future). Single-use is enforced separately via
/// [`aws_iid_uniqueness_key`].
pub fn check_aws_iid_fresh(pending_time: Option<i64>, now_unix: i64) -> Result<(), FreshnessError> {
    let pending = pending_time.ok_or(FreshnessError::MissingFreshness("pendingTime"))?;
    if pending > now_unix + IID_FRESHNESS_SKEW_SECS {
        return Err(FreshnessError::Stale);
    }
    if now_unix - pending > IID_FRESHNESS_WINDOW_SECS {
        return Err(FreshnessError::Stale);
    }
    Ok(())
}

/// Deterministic single-use key for an AWS IID: `hash(document) +
/// instanceId`. Binds replay prevention to the exact signed bytes so the
/// same document can't be redeemed twice, even inside the freshness
/// window.
pub fn aws_iid_uniqueness_key(document_bytes: &[u8], instance_id: &str) -> String {
    let digest = Sha256::digest(document_bytes);
    format!("awsiid:{}:{}", hex_encode(&digest), instance_id)
}

/// Verifier for AWS IIDs. Holds a map of trusted Ed25519 verifying
/// keys keyed by SHA-256 of their SPKI / raw bytes.
pub struct AwsIidVerifier {
    keys: RwLock<HashMap<String, VerifyingKey>>,
}

impl AwsIidVerifier {
    pub fn new() -> Self {
        Self {
            keys: RwLock::new(HashMap::new()),
        }
    }

    /// Stable key identifier used by the wire (`key_id`).
    pub fn compute_key_id(verifying_key: &VerifyingKey) -> String {
        let bytes = verifying_key.to_bytes();
        let digest = Sha256::digest(bytes);
        hex_encode(&digest)
    }

    /// Add a trusted signing key to the verifier. Returns the
    /// `key_id` the test fixture (or operator config loader) should
    /// embed in the `proof.key_id` field.
    pub fn add_trusted_key(&self, key: VerifyingKey) -> String {
        let key_id = Self::compute_key_id(&key);
        self.keys.write().expect("trusted-key map poisoned").insert(key_id.clone(), key);
        key_id
    }

    /// Validate the proof, returning the asserted instance facts.
    pub fn verify(&self, proof: &AwsIidProof) -> Result<AwsIidDocument, AwsIidError> {
        let key = {
            let guard = self.keys.read().expect("trusted-key map poisoned");
            guard.get(&proof.key_id).copied()
        };
        let Some(key) = key else {
            return Err(AwsIidError::UntrustedSigner(proof.key_id.clone()));
        };

        let document_bytes = B64
            .decode(proof.document.as_bytes())
            .map_err(|e| AwsIidError::Malformed(format!("document b64: {e}")))?;
        let sig_bytes = B64
            .decode(proof.signature.as_bytes())
            .map_err(|e| AwsIidError::Malformed(format!("signature b64: {e}")))?;
        let sig_array: [u8; 64] = sig_bytes
            .as_slice()
            .try_into()
            .map_err(|_| AwsIidError::Malformed("signature length != 64".to_string()))?;
        let signature = Signature::from_bytes(&sig_array);

        key.verify(&document_bytes, &signature).map_err(|_| AwsIidError::BadSignature)?;

        let doc: AwsIidDocument = serde_json::from_slice(&document_bytes)
            .map_err(|e| AwsIidError::Malformed(format!("document json: {e}")))?;
        Ok(doc)
    }
}

impl Default for AwsIidVerifier {
    fn default() -> Self {
        Self::new()
    }
}

// ===========================================================================
// GCP / Azure IID (SC13 — same simplified detached-signature wire shape)
// ===========================================================================

/// Decoded fields the GCP IID asserts about the instance.
///
/// In production, GCP IIDs are JWTs signed by Google's metadata
/// service; for SC13's structural-conformance scope we accept the
/// same simplified detached-signature shape as [`AwsIidProof`], with
/// GCP-flavored field names so the in-guest enroller can serialize
/// the underlying metadata-server JSON document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GcpIidDocument {
    /// GCE instance id (a uint64 in production; string here).
    #[serde(rename = "instanceId")]
    pub instance_id: String,
    /// Compute zone (`us-central1-a`).
    pub zone: String,
    /// Project number (numeric string).
    #[serde(rename = "projectNumber")]
    pub project_number: String,
    /// Tenant identifier bound by the provisioner.
    #[serde(rename = "tenantId")]
    pub org_id: String,
    /// Optional project identifier.
    #[serde(rename = "projectId", skip_serializing_if = "Option::is_none", default)]
    pub project_id: Option<String>,
    /// JWT-style freshness/replay claims (see [`JwtFreshnessClaims`]).
    /// In production the GCP metadata token is a real JWT carrying
    /// `iat`/`exp`/`jti`/`aud`; the simplified detached-signature shape
    /// inlines them here so the same freshness + single-use binding
    /// applies.
    #[serde(flatten)]
    pub freshness: JwtFreshnessClaims,
}

/// JSON shape the daemon POSTs in `proof` for `method=iid_gcp`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GcpIidProof {
    /// Base64-encoded JSON of [`GcpIidDocument`].
    pub document: String,
    /// Base64-encoded Ed25519 signature over the raw document bytes.
    pub signature: String,
    /// Hex SHA-256 of the signer's SPKI.
    pub key_id: String,
}

/// Decoded fields the Azure IMDS attestation document asserts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AzureIidDocument {
    /// VM resource id (`/subscriptions/<sub>/...`).
    #[serde(rename = "vmId")]
    pub vm_id: String,
    /// Subscription id (GUID).
    #[serde(rename = "subscriptionId")]
    pub subscription_id: String,
    /// Resource group name.
    #[serde(rename = "resourceGroupName")]
    pub resource_group_name: String,
    /// Tenant identifier bound by the provisioner.
    #[serde(rename = "tenantId")]
    pub org_id: String,
    /// Optional project identifier.
    #[serde(rename = "projectId", skip_serializing_if = "Option::is_none", default)]
    pub project_id: Option<String>,
    /// JWT-style freshness/replay claims (see [`JwtFreshnessClaims`]).
    /// The Azure IMDS attestation document is a real JWT in production.
    #[serde(flatten)]
    pub freshness: JwtFreshnessClaims,
}

/// JSON shape the daemon POSTs in `proof` for `method=iid_azure`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AzureIidProof {
    /// Base64-encoded JSON of [`AzureIidDocument`].
    pub document: String,
    /// Base64-encoded Ed25519 signature over the raw document bytes.
    pub signature: String,
    /// Hex SHA-256 of the signer's SPKI.
    pub key_id: String,
}

/// SC29 (AF 4.1): shared decoded document for the workload-identity
/// enrollment methods (`iid_oci`, `k8s_projected_token`,
/// `nomad_workload_identity`). As with the GCP/Azure paths, the
/// structural-conformance scope accepts the simplified detached-
/// signature wire shape; production swaps each verifier for its native
/// proof (OCI instance principal, the K8s TokenReview API, Nomad's
/// workload-identity JWKS) once the live-cloud harness lands.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkloadIdentityDocument {
    /// Stable workload identifier — OCI instance OCID, K8s pod UID, or
    /// Nomad allocation id — bound into the issued SVID.
    #[serde(rename = "instanceId")]
    pub instance_id: String,
    /// Tenant identifier bound by the provisioner.
    #[serde(rename = "tenantId")]
    pub org_id: String,
    /// Optional project identifier.
    #[serde(rename = "projectId", skip_serializing_if = "Option::is_none", default)]
    pub project_id: Option<String>,
    /// JWT-style freshness/replay claims (see [`JwtFreshnessClaims`]).
    /// The OCI instance-principal token, the K8s projected
    /// service-account token, and the Nomad workload-identity JWT all
    /// carry `iat`/`exp`/`jti`/`aud` in production.
    #[serde(flatten)]
    pub freshness: JwtFreshnessClaims,
}

/// JSON shape the daemon POSTs in `proof` for the workload-identity
/// methods. Identical wire shape to [`GcpIidProof`] / [`AzureIidProof`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkloadIdentityProof {
    /// Base64-encoded JSON of [`WorkloadIdentityDocument`].
    pub document: String,
    /// Base64-encoded Ed25519 signature over the raw document bytes.
    pub signature: String,
    /// Hex SHA-256 of the signer's SPKI.
    pub key_id: String,
}

/// Generic Ed25519-based detached-signature verifier. Used by both
/// the GCP and Azure IID paths in SC13 — the production code will swap
/// each for its native verification (Google's JWT / Azure's
/// JWT-with-RSA-signed-attestation-document) once the live-cloud
/// harness in SC15 lands.
pub struct GenericIidVerifier {
    keys: RwLock<HashMap<String, VerifyingKey>>,
}

impl GenericIidVerifier {
    pub fn new() -> Self {
        Self {
            keys: RwLock::new(HashMap::new()),
        }
    }

    /// Stable key identifier used by the wire (`key_id`).
    pub fn compute_key_id(verifying_key: &VerifyingKey) -> String {
        let bytes = verifying_key.to_bytes();
        let digest = Sha256::digest(bytes);
        hex_encode(&digest)
    }

    /// Add a trusted signing key.
    pub fn add_trusted_key(&self, key: VerifyingKey) -> String {
        let key_id = Self::compute_key_id(&key);
        self.keys.write().expect("trusted-key map poisoned").insert(key_id.clone(), key);
        key_id
    }

    /// Verify a proof and return the raw document bytes. The caller
    /// decodes the JSON into [`GcpIidDocument`] / [`AzureIidDocument`].
    pub fn verify_raw(
        &self,
        document_b64: &str,
        signature_b64: &str,
        key_id: &str,
    ) -> Result<Vec<u8>, AwsIidError> {
        let key = {
            let guard = self.keys.read().expect("trusted-key map poisoned");
            guard.get(key_id).copied()
        };
        let Some(key) = key else {
            return Err(AwsIidError::UntrustedSigner(key_id.to_string()));
        };
        let document_bytes = B64
            .decode(document_b64.as_bytes())
            .map_err(|e| AwsIidError::Malformed(format!("document b64: {e}")))?;
        let sig_bytes = B64
            .decode(signature_b64.as_bytes())
            .map_err(|e| AwsIidError::Malformed(format!("signature b64: {e}")))?;
        let sig_array: [u8; 64] = sig_bytes
            .as_slice()
            .try_into()
            .map_err(|_| AwsIidError::Malformed("signature length != 64".to_string()))?;
        let signature = Signature::from_bytes(&sig_array);
        key.verify(&document_bytes, &signature).map_err(|_| AwsIidError::BadSignature)?;
        Ok(document_bytes)
    }
}

impl Default for GenericIidVerifier {
    fn default() -> Self {
        Self::new()
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use rand::rngs::OsRng;

    fn doc_bytes() -> Vec<u8> {
        serde_json::to_vec(&AwsIidDocument {
            instance_id: "i-deadbeef".to_string(),
            region: "us-east-1".to_string(),
            account_id: "123456789012".to_string(),
            org_id: "tenant-1".to_string(),
            project_id: None,
            pending_time: Some(0),
        })
        .unwrap()
    }

    fn proof_for(signing_key: &SigningKey, key_id: &str, document_bytes: &[u8]) -> AwsIidProof {
        use ed25519_dalek::Signer;
        let sig = signing_key.sign(document_bytes);
        AwsIidProof {
            document: B64.encode(document_bytes),
            signature: B64.encode(sig.to_bytes()),
            key_id: key_id.to_string(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn happy_path_verifies_and_returns_doc() {
        let verifier = AwsIidVerifier::new();
        let sk = SigningKey::generate(&mut OsRng);
        let key_id = verifier.add_trusted_key(sk.verifying_key());
        let doc = doc_bytes();
        let proof = proof_for(&sk, &key_id, &doc);

        let parsed = verifier.verify(&proof).expect("verify ok");
        assert_eq!(parsed.instance_id, "i-deadbeef");
        assert_eq!(parsed.org_id, "tenant-1");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn untrusted_signer_rejected() {
        let verifier = AwsIidVerifier::new();
        let sk = SigningKey::generate(&mut OsRng);
        // Don't register the key.
        let key_id = AwsIidVerifier::compute_key_id(&sk.verifying_key());
        let doc = doc_bytes();
        let proof = proof_for(&sk, &key_id, &doc);

        match verifier.verify(&proof) {
            Err(AwsIidError::UntrustedSigner(_)) => {}
            other => panic!("expected UntrustedSigner, got {:?}", other),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bad_signature_rejected() {
        let verifier = AwsIidVerifier::new();
        let sk = SigningKey::generate(&mut OsRng);
        let key_id = verifier.add_trusted_key(sk.verifying_key());
        let doc = doc_bytes();
        let mut proof = proof_for(&sk, &key_id, &doc);
        // Tamper the doc base64 (still valid base64, but doesn't
        // match the signed bytes).
        proof.document = B64.encode(b"different-document");

        match verifier.verify(&proof) {
            Err(AwsIidError::BadSignature) | Err(AwsIidError::Malformed(_)) => {}
            other => panic!("expected BadSignature, got {:?}", other),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn jwt_freshness_accepts_fresh_rejects_stale_and_expired() {
        let now = 1_000_000i64;
        // Fresh: iat == now, no exp.
        let fresh = JwtFreshnessClaims {
            iat: Some(now),
            ..Default::default()
        };
        assert!(fresh.check_fresh(now).is_ok());

        // Stale: iat older than the window.
        let stale = JwtFreshnessClaims {
            iat: Some(now - IID_FRESHNESS_WINDOW_SECS - 1),
            ..Default::default()
        };
        assert!(matches!(stale.check_fresh(now), Err(FreshnessError::Stale)));

        // Expired: exp in the past, even with a fresh iat.
        let expired = JwtFreshnessClaims {
            iat: Some(now),
            exp: Some(now - 1),
            ..Default::default()
        };
        assert!(matches!(
            expired.check_fresh(now),
            Err(FreshnessError::Stale)
        ));

        // Missing iat fails closed.
        let missing = JwtFreshnessClaims::default();
        assert!(matches!(
            missing.check_fresh(now),
            Err(FreshnessError::MissingFreshness("iat"))
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn jwt_freshness_audience_mismatch_rejected() {
        let now = 1_000_000i64;
        let wrong_aud = JwtFreshnessClaims {
            iat: Some(now),
            aud: Some("someone-else".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            wrong_aud.check_fresh(now),
            Err(FreshnessError::AudienceMismatch)
        ));
        let right_aud = JwtFreshnessClaims {
            iat: Some(now),
            aud: Some(AH_ENROLLMENT_AUDIENCE.to_string()),
            ..Default::default()
        };
        assert!(right_aud.check_fresh(now).is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn jwt_single_use_key_prefers_jti_else_derives() {
        let with_jti = JwtFreshnessClaims {
            iat: Some(1),
            jti: Some("abc".to_string()),
            ..Default::default()
        };
        assert_eq!(with_jti.single_use_key(b"doc"), "jwtjti:abc");

        // Without jti, the key is deterministic for identical claims+doc
        // and differs when the document differs.
        let no_jti = JwtFreshnessClaims {
            iat: Some(1),
            sub: Some("workload".to_string()),
            ..Default::default()
        };
        let k1 = no_jti.single_use_key(b"doc-a");
        let k2 = no_jti.single_use_key(b"doc-a");
        let k3 = no_jti.single_use_key(b"doc-b");
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
        assert!(k1.starts_with("jwtdoc:"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn aws_iid_freshness_and_uniqueness_key() {
        let now = 1_000_000i64;
        assert!(check_aws_iid_fresh(Some(now), now).is_ok());
        assert!(matches!(
            check_aws_iid_fresh(Some(now - IID_FRESHNESS_WINDOW_SECS - 1), now),
            Err(FreshnessError::Stale)
        ));
        assert!(matches!(
            check_aws_iid_fresh(None, now),
            Err(FreshnessError::MissingFreshness("pendingTime"))
        ));

        let k1 = aws_iid_uniqueness_key(b"doc", "i-123");
        let k2 = aws_iid_uniqueness_key(b"doc", "i-123");
        let k3 = aws_iid_uniqueness_key(b"other", "i-123");
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
        assert!(k1.starts_with("awsiid:"));
    }
}
