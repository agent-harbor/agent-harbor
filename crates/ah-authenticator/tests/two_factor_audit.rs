// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M10 verification: every read / decryption of a 2FA secret emits exactly one
//! audit event, and the audit row contains NONE of the seed or the derived
//! code — only non-secret metadata.

use ah_authenticator::{
    AuthenticatorService, FactorChallenge, FactorKind, RecordingAuditSink, SecretTier, TotpParams,
    TotpVaultAuthenticator, TwoFactorSeedStore,
};
use ah_vault_crypto::SymmetricKey;

/// The RFC 6238 seed, Base32-encoded.
const RFC6238_BASE32: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
/// The raw ASCII secret the Base32 above decodes to (RFC 6238 Appendix B).
const RFC6238_RAW: &str = "12345678901234567890";

#[test]
fn test_two_factor_decryption_is_audited() {
    let audit = RecordingAuditSink::new();
    let store = TwoFactorSeedStore::new(SymmetricKey::generate());
    store.enroll_base32("acme/login", RFC6238_BASE32).unwrap();
    let auth = TotpVaultAuthenticator::new(store, TotpParams::default(), audit);

    // No decryption yet -> no audit rows.
    assert!(auth_audit(&auth).is_empty());

    // One decryption.
    let resp = auth.satisfy_at("acme/login", 59).expect("satisfy");
    let code = resp.take_value().expect("code");

    // Exactly one audit event for the single decryption.
    let events = auth_audit(&auth);
    assert_eq!(events.len(), 1, "exactly one audit event per decryption");
    let ev = &events[0];

    // The row records the correct non-secret dimensions.
    assert_eq!(ev.action, "two_factor_secret_decrypted");
    assert_eq!(ev.provider, "totp-vault");
    assert_eq!(ev.kind, FactorKind::Totp);
    assert_eq!(ev.tier, SecretTier::TwoFactor, "stricter-tier collection");
    assert_eq!(ev.account, "acme/login");
    // The audit row correlates with the response it produced.
    assert_eq!(ev.response_id, resp.provenance().response_id);

    // --- The audit row must NOT contain the seed or the derived code. -------
    // Serialize the whole event to JSON and assert no secret substring appears.
    let serialized = serde_json::to_string(ev).expect("serialize audit row");
    assert!(
        !serialized.contains(RFC6238_BASE32),
        "audit row leaked the Base32 seed: {serialized}",
    );
    assert!(
        !serialized.contains(RFC6238_RAW),
        "audit row leaked the raw seed: {serialized}",
    );
    assert!(
        !serialized.contains(&code),
        "audit row leaked the derived TOTP code: {serialized}",
    );

    // A second decryption emits a second, independent event.
    let resp2 = auth.satisfy_at("acme/login", 1111111109).expect("satisfy");
    let _ = resp2.take_value();
    let events = auth_audit(&auth);
    assert_eq!(events.len(), 2, "each decryption audits exactly once");
    assert_ne!(
        events[0].response_id, events[1].response_id,
        "each decryption gets a distinct response id",
    );
}

#[tokio::test]
async fn unaudited_lookup_failure_emits_no_event() {
    // A `satisfy` for an account with no enrolled seed fails BEFORE any
    // decryption, so it must not produce an audit row (we only audit actual
    // decryptions).
    let audit = RecordingAuditSink::new();
    let store = TwoFactorSeedStore::new(SymmetricKey::generate());
    let auth = TotpVaultAuthenticator::new(store, TotpParams::default(), audit);

    let err = auth
        .satisfy(&FactorChallenge::totp("missing/acct"))
        .await
        .expect_err("no seed enrolled");
    let _ = err;
    assert!(
        auth_audit(&auth).is_empty(),
        "a failed lookup decrypts nothing and audits nothing",
    );
}

/// Borrow the recording sink out of the authenticator. The authenticator owns
/// its audit sink; we read it back via this helper to keep the test terse.
fn auth_audit(
    auth: &TotpVaultAuthenticator<RecordingAuditSink>,
) -> Vec<ah_authenticator::AuditEvent> {
    auth.audit_sink().events()
}
