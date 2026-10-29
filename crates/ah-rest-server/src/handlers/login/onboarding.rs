// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The onboarding-method catalog behind `onboardingMethods`
//! (`specs/Account-Onboarding.md` §"The descriptor extension" and
//! §"Provider catalog").
//!
//! Pure data: for each canonical provider key, the ways to add an account,
//! most preferred first. Two invariants are enforced by construction rather
//! than by convention:
//!
//! * `custody` is computed from the credential kind through
//!   [`CredentialKind::scope`], the same function the storage path uses, so the
//!   descriptor can never promise a custody the vault will not honor;
//! * the coding-plan methods (Kimi, Z.ai, MiniMax) are built from
//!   [`ah_subscriptions::coding_plan::recipe_for`], so the companion fields and
//!   the dashboard URLs have one source.

use ah_credentials::{CredentialKind, CredentialScope};
use ah_rest_api_contract::{
    OnboardingCredentialKind, OnboardingCustody, OnboardingField, OnboardingMethod,
    OnboardingMethodKind,
};
use ah_subscriptions::ProviderFamily;
use ah_subscriptions::coding_plan::recipe_for;

/// The onboarding methods for a canonical provider key (the output of
/// `canonical_provider`), most preferred first. Unknown keys get none.
pub(super) fn onboarding_methods_for(key: &str) -> Vec<OnboardingMethod> {
    match key {
        // `claude setup-token` mints a ~1 year OAuth token
        // (`CLAUDE_CODE_OAUTH_TOKEN`), a long-lived issued token in
        // `ah_credentials::CredentialKind`'s classification.
        "claude" => vec![
            method(
                OnboardingMethodKind::SetupToken,
                CredentialKind::LongLivedIssuedToken,
                true,
                "setup-token",
                None,
                vec![secret_field(
                    "token",
                    "Token from `claude setup-token`",
                    None,
                )],
            ),
            browser_session(),
        ],
        // `codex login` stores a rotating ChatGPT OAuth token.
        "chatgpt" => vec![
            method(
                OnboardingMethodKind::CliLogin,
                CredentialKind::RotatingToken,
                true,
                "codex login",
                None,
                vec![],
            ),
            browser_session(),
        ],
        // Google's refresh token is reusable (`RefreshTokenSemantics::Reusable`),
        // which `CredentialKind` classifies as a long-lived issued token.
        "gemini" => vec![
            method(
                OnboardingMethodKind::CliLogin,
                CredentialKind::LongLivedIssuedToken,
                true,
                "Gemini CLI sign-in",
                None,
                vec![],
            ),
            browser_session(),
        ],
        // `CURSOR_API_KEY` is a long-lived issued token (`kind.rs`).
        "cursor" => vec![
            method(
                OnboardingMethodKind::ApiKey,
                CredentialKind::LongLivedIssuedToken,
                true,
                "API key",
                Some(CURSOR_DASHBOARD),
                vec![secret_field("api_key", "API key", Some(CURSOR_DASHBOARD))],
            ),
            browser_session(),
        ],
        "grok" => vec![OnboardingMethod {
            preferred: true,
            ..browser_session()
        }],
        "kimi" => coding_plan_methods(ProviderFamily::Moonshot),
        "zai" => coding_plan_methods(ProviderFamily::Zai),
        "minimax" => coding_plan_methods(ProviderFamily::MiniMax),
        _ => vec![],
    }
}

/// Cursor's dashboard, where API keys are created (Integrations).
const CURSOR_DASHBOARD: &str = "https://cursor.com/dashboard";

/// Build a method, deriving `custody` from the credential kind.
fn method(
    kind: OnboardingMethodKind,
    credential_kind: CredentialKind,
    preferred: bool,
    label: &str,
    help_url: Option<&str>,
    fields: Vec<OnboardingField>,
) -> OnboardingMethod {
    OnboardingMethod {
        kind,
        credential_kind: contract_credential_kind(credential_kind),
        custody: contract_custody(credential_kind.scope()),
        preferred,
        label: label.to_string(),
        help_url: help_url.map(str::to_string),
        fields,
    }
}

/// The browser sign-in fallback every interactive provider offers, captured
/// into the Agent Browser Profile. Not preferred unless a provider has nothing
/// better.
fn browser_session() -> OnboardingMethod {
    method(
        OnboardingMethodKind::BrowserSession,
        CredentialKind::BrowserSession,
        false,
        "Browser sign-in",
        None,
        vec![],
    )
}

/// The single `api_key` method of a coding-plan family, from its recipe: the
/// key, then each required companion, all pointing at the recipe's first
/// dashboard. The recipe's primary credential is always `StaticKey`
/// (enforced by a test in `ah-subscriptions`).
fn coding_plan_methods(family: ProviderFamily) -> Vec<OnboardingMethod> {
    let Some(recipe) = recipe_for(family) else {
        return vec![];
    };
    let dashboard = recipe.dashboard_urls.first().copied();
    let mut fields = vec![secret_field("api_key", "API key", dashboard)];
    fields.extend(
        recipe.required_companions.iter().map(|&name| OnboardingField {
            name: name.to_string(),
            label: companion_label(name),
            required: true,
            // Companions are account identifiers (MiniMax's GroupId), not secrets.
            secret: false,
            pattern: None,
            help_url: dashboard.map(str::to_string),
        }),
    );
    vec![method(
        OnboardingMethodKind::ApiKey,
        CredentialKind::StaticKey,
        true,
        "API key",
        dashboard,
        fields,
    )]
}

/// The display label for a recipe companion field.
fn companion_label(name: &str) -> String {
    match name {
        "group_id" => "Group ID".to_string(),
        other => other.replace('_', " "),
    }
}

/// A required secret input.
fn secret_field(name: &str, label: &str, help_url: Option<&str>) -> OnboardingField {
    OnboardingField {
        name: name.to_string(),
        label: label.to_string(),
        required: true,
        secret: true,
        pattern: None,
        help_url: help_url.map(str::to_string),
    }
}

/// `CredentialKind` → its contract mirror (same kebab-case spelling).
fn contract_credential_kind(kind: CredentialKind) -> OnboardingCredentialKind {
    match kind {
        CredentialKind::StaticKey => OnboardingCredentialKind::StaticKey,
        CredentialKind::LongLivedIssuedToken => OnboardingCredentialKind::LongLivedIssuedToken,
        CredentialKind::RotatingToken => OnboardingCredentialKind::RotatingToken,
        CredentialKind::BrowserSession => OnboardingCredentialKind::BrowserSession,
    }
}

/// `CredentialScope` → its contract mirror.
fn contract_custody(scope: CredentialScope) -> OnboardingCustody {
    match scope {
        CredentialScope::Shared => OnboardingCustody::Shared,
        CredentialScope::ExecutorScoped => OnboardingCustody::ExecutorScoped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every provider key the catalog serves.
    const KEYS: &[&str] = &[
        "claude", "chatgpt", "gemini", "cursor", "grok", "kimi", "zai", "minimax",
    ];

    /// The inverse of [`contract_credential_kind`], to recompute custody from
    /// what the descriptor actually serves.
    fn storage_kind(kind: OnboardingCredentialKind) -> CredentialKind {
        match kind {
            OnboardingCredentialKind::StaticKey => CredentialKind::StaticKey,
            OnboardingCredentialKind::LongLivedIssuedToken => CredentialKind::LongLivedIssuedToken,
            OnboardingCredentialKind::RotatingToken => CredentialKind::RotatingToken,
            OnboardingCredentialKind::BrowserSession => CredentialKind::BrowserSession,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn every_provider_has_exactly_one_preferred_method_first() {
        for key in KEYS {
            let methods = onboarding_methods_for(key);
            assert!(!methods.is_empty(), "{key} offers no onboarding method");
            assert_eq!(
                methods.iter().filter(|m| m.preferred).count(),
                1,
                "{key} must have exactly one preferred method"
            );
            assert!(
                methods[0].preferred,
                "{key}: the preferred method comes first"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn custody_always_matches_the_storage_scope() {
        for key in KEYS {
            for m in onboarding_methods_for(key) {
                assert_eq!(
                    m.custody,
                    contract_custody(storage_kind(m.credential_kind).scope()),
                    "{key} {:?}: custody contradicts CredentialKind::scope",
                    m.kind
                );
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn coding_plans_are_key_first_static_keys_with_secret_key_field() {
        for key in ["kimi", "zai", "minimax"] {
            let methods = onboarding_methods_for(key);
            assert_eq!(
                methods.len(),
                1,
                "{key}: key-first, no session method offered"
            );
            let m = &methods[0];
            assert_eq!(m.kind, OnboardingMethodKind::ApiKey);
            assert_eq!(m.credential_kind, OnboardingCredentialKind::StaticKey);
            assert_eq!(m.custody, OnboardingCustody::Shared);
            assert!(m.help_url.as_deref().is_some_and(|u| u.starts_with("https://")));
            let api_key = &m.fields[0];
            assert_eq!(api_key.name, "api_key");
            assert!(api_key.secret && api_key.required);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn minimax_requires_a_non_secret_group_id_companion() {
        let methods = onboarding_methods_for("minimax");
        let group = methods[0]
            .fields
            .iter()
            .find(|f| f.name == "group_id")
            .expect("MiniMax collects group_id");
        assert!(group.required);
        assert!(!group.secret, "group_id is an identifier, not a secret");
        assert_eq!(group.label, "Group ID");
        assert_eq!(
            group.help_url.as_deref(),
            Some("https://platform.minimax.io")
        );
        // Kimi and Z.ai need only the key.
        assert_eq!(onboarding_methods_for("kimi")[0].fields.len(), 1);
        assert_eq!(onboarding_methods_for("zai")[0].fields.len(), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unknown_provider_offers_no_method() {
        assert!(onboarding_methods_for("unknown").is_empty());
    }
}
