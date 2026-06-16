// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exercises the WebAuthn authenticator's store / audit / provenance logic with
//! a deterministic software double standing in for a CTAP2 authenticator. A
//! genuine assertion needs hardware (or a software authenticator such as
//! `webauthn-authenticator-rs`); this double verifies everything in the crate
//! except the transport-specific signing primitive.

use ah_authenticator::{
    AuthenticatorError, AuthenticatorService, FactorChallenge, FactorKind, RecordingAuditSink,
    SecretTier, TwoFactorSeedStore, WebAuthnAssertion, WebAuthnAssertionSigner,
    WebAuthnVaultAuthenticator,
};
use ah_vault_crypto::SymmetricKey;

/// Deterministic software double: "signs" by HMAC-like concatenation so the
/// output is reproducible without hardware. NOT a real WebAuthn signature.
struct SoftwareSigner;

impl WebAuthnAssertionSigner for SoftwareSigner {
    fn assert(
        &self,
        passkey_handle: &[u8],
        challenge: &[u8],
    ) -> Result<WebAuthnAssertion, AuthenticatorError> {
        if passkey_handle.is_empty() {
            return Err(AuthenticatorError::WebAuthn("empty passkey".to_string()));
        }
        // The "signature" deterministically binds the handle to the challenge.
        let mut sig = passkey_handle.to_vec();
        sig.extend_from_slice(challenge);
        Ok(WebAuthnAssertion {
            signature: sig,
            authenticator_data: vec![0x01, 0x00, 0x00, 0x00, 0x01],
            client_data_json: Vec::new(),
            credential_id: b"cred-1".to_vec(),
        })
    }
}

#[tokio::test]
async fn webauthn_double_produces_assertion_and_audits_decryption() {
    let audit = RecordingAuditSink::new();
    let store = TwoFactorSeedStore::new(SymmetricKey::generate());
    // The "passkey handle" is opaque private credential material, stored in the
    // stricter-tier collection just like a TOTP seed.
    store.enroll_raw("acme/login", b"passkey-private-handle").unwrap();
    let auth = WebAuthnVaultAuthenticator::new(store, SoftwareSigner, audit);

    let challenge = FactorChallenge::webauthn("acme/login", b"rp-challenge-bytes".to_vec());
    let resp = auth.satisfy(&challenge).await.expect("assertion");

    // Provenance.
    assert_eq!(resp.provenance().provider, "webauthn-vault");
    assert_eq!(resp.provenance().kind, FactorKind::WebAuthn);
    // The opaque value is a JSON blob carrying base64url assertion fields, and
    // must be single-use.
    let value = resp.take_value().expect("assertion value");
    assert!(value.contains("signature"));
    assert!(value.contains("credentialId"));
    assert!(resp.take_value().is_none(), "single-use");

    // Decrypting the passkey handle was audited exactly once, with no secret.
    let events = auth.audit_sink().events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, FactorKind::WebAuthn);
    assert_eq!(events[0].tier, SecretTier::TwoFactor);
    let serialized = serde_json::to_string(&events[0]).unwrap();
    assert!(!serialized.contains("passkey-private-handle"));
}

#[tokio::test]
async fn webauthn_rejects_missing_challenge_bytes() {
    let store = TwoFactorSeedStore::new(SymmetricKey::generate());
    store.enroll_raw("acme/login", b"handle").unwrap();
    let auth = WebAuthnVaultAuthenticator::new(store, SoftwareSigner, RecordingAuditSink::new());

    // No challenge bytes -> rejected before any decryption.
    let bad = FactorChallenge::webauthn("acme/login", Vec::new());
    assert!(auth.satisfy(&bad).await.is_err());
    assert!(
        auth.audit_sink().events().is_empty(),
        "rejected before decryption, so unaudited",
    );
}
