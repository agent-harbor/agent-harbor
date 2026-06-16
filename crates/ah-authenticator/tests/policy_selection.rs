// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Policy-driven selection among registered providers: capability filtering +
//! trust ordering.

use ah_authenticator::{
    AuthenticatorError, AuthenticatorRegistry, AuthenticatorService, FactorChallenge, FactorKind,
    FactorProvenance, FactorResponse, NullAuditSink, TotpParams, TotpVaultAuthenticator,
    TrustLevel, TwoFactorSeedStore,
};
use ah_vault_crypto::SymmetricKey;
use async_trait::async_trait;
use std::sync::Arc;
use uuid::Uuid;

const RFC6238_BASE32: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

/// Minimal provider that records which one was selected by returning its id as
/// the response value. Capabilities are configurable.
struct MarkerProvider {
    id: String,
    caps: Vec<FactorKind>,
}

#[async_trait]
impl AuthenticatorService for MarkerProvider {
    fn provider_id(&self) -> &str {
        &self.id
    }
    fn capabilities(&self) -> &[FactorKind] {
        &self.caps
    }
    async fn satisfy(
        &self,
        challenge: &FactorChallenge,
    ) -> Result<FactorResponse, AuthenticatorError> {
        Ok(FactorResponse::new(
            self.id.clone(),
            FactorProvenance {
                provider: self.id.clone(),
                kind: challenge.kind,
                response_id: Uuid::now_v7(),
                issued_at: chrono::Utc::now(),
                valid_until: None,
            },
        ))
    }
}

#[tokio::test]
async fn highest_trust_provider_wins_for_supported_kind() {
    let stored = Arc::new(MarkerProvider {
        id: "stored".to_string(),
        caps: vec![FactorKind::Totp],
    });
    let human = Arc::new(MarkerProvider {
        id: "human".to_string(),
        caps: vec![FactorKind::Totp, FactorKind::WebAuthn],
    });
    let registry = AuthenticatorRegistry::new()
        .register(stored, TrustLevel::StoredSecret)
        .register(human, TrustLevel::Human);

    // Both can answer TOTP; the higher-trust (human) provider is selected.
    let resp = registry.satisfy(&FactorChallenge::totp("acct")).await.unwrap();
    assert_eq!(resp.take_value().as_deref(), Some("human"));
}

#[tokio::test]
async fn capability_filter_excludes_incapable_providers() {
    // A real TOTP provider (StoredSecret) + a human that only does WebAuthn.
    let store = TwoFactorSeedStore::new(SymmetricKey::generate());
    store.enroll_base32("acct", RFC6238_BASE32).unwrap();
    let totp = Arc::new(TotpVaultAuthenticator::new(
        store,
        TotpParams::default(),
        NullAuditSink,
    ));
    let webauthn_only = Arc::new(MarkerProvider {
        id: "human-webauthn".to_string(),
        caps: vec![FactorKind::WebAuthn],
    });
    let registry = AuthenticatorRegistry::new()
        .register(webauthn_only, TrustLevel::Human)
        .register(totp, TrustLevel::StoredSecret);

    // Only the TOTP provider can answer a TOTP challenge, despite the human
    // having higher trust — capability filter comes first.
    let resp = registry.satisfy(&FactorChallenge::totp("acct")).await.unwrap();
    assert_eq!(resp.provenance().provider, "totp-vault");

    // No provider can answer an SMS challenge.
    let err = registry
        .satisfy(&FactorChallenge::human(FactorKind::Sms, "acct"))
        .await
        .expect_err("no SMS provider");
    assert!(matches!(
        err,
        AuthenticatorError::NoProvider(FactorKind::Sms)
    ));
}
