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
    pub tenant_id: String,
    /// Optional project identifier.
    #[serde(rename = "projectId", skip_serializing_if = "Option::is_none", default)]
    pub project_id: Option<String>,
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
            tenant_id: "tenant-1".to_string(),
            project_id: None,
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
    fn happy_path_verifies_and_returns_doc() {
        let verifier = AwsIidVerifier::new();
        let sk = SigningKey::generate(&mut OsRng);
        let key_id = verifier.add_trusted_key(sk.verifying_key());
        let doc = doc_bytes();
        let proof = proof_for(&sk, &key_id, &doc);

        let parsed = verifier.verify(&proof).expect("verify ok");
        assert_eq!(parsed.instance_id, "i-deadbeef");
        assert_eq!(parsed.tenant_id, "tenant-1");
    }

    #[test]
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
}
