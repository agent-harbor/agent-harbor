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
//! * the coding-plan methods (Kimi Code, the Kimi API Platform, Z.ai,
//!   MiniMax) are built from
//!   [`ah_subscriptions::coding_plan::recipe_for`], so the companion fields and
//!   the dashboard URLs have one source.

use std::collections::BTreeMap;

use ah_credentials::onboarding::{KeyPlan, KeySubmission};
use ah_credentials::{CredentialKind, CredentialScope};
use ah_rest_api_contract::{
    LoginCapabilitiesResponse, OnboardingCredentialKind, OnboardingCustody, OnboardingField,
    OnboardingMethod, OnboardingMethodKind,
};
use ah_subscriptions::ProviderFamily;
use ah_subscriptions::coding_plan::recipe_for;

/// Why a submission cannot become a [`KeySubmission`]. The messages name
/// fields, never their values.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubmissionError {
    /// The provider offers no method of that name, or none at all.
    #[error("{provider} offers no `{wanted}` onboarding method")]
    NoMethod {
        /// The provider's display name.
        provider: String,
        /// The method asked for (`preferred` when none was).
        wanted: String,
    },
    /// The chosen method is not key-shaped (a sign-in or CLI login), which
    /// this path does not drive.
    #[error(
        "{provider} is added with `{method}`, which `ah accounts add` / `POST /api/v1/accounts` \
         do not drive yet; use `ah credentials add` or `ah credentials import`"
    )]
    NotKeyShaped {
        /// The provider's display name.
        provider: String,
        /// The method's label.
        method: String,
    },
    /// The method mints a token with the provider's own CLI, which needs the
    /// operator's terminal and browser. `POST /api/v1/accounts` never starts
    /// that CLI (`specs/Hard-Credential-Enrollment-and-Transfer.md` section
    /// 1.5.2); it stores a token pasted into the secret field.
    #[error(
        "{provider}'s `{method}` method mints a token with the provider's own CLI on the \
         operator's machine, which this endpoint never starts; run `ah accounts add \
         {provider_key} --method setup-token` there, or send a token already minted by \
         `claude setup-token` in the `token` field"
    )]
    MintsLocally {
        /// The provider's display name.
        provider: String,
        /// The provider's canonical key, for the command to run.
        provider_key: String,
        /// The method's label.
        method: String,
    },
    /// A field the method does not declare.
    #[error("{provider} has no field '{field}'")]
    UnknownField {
        /// The provider's display name.
        provider: String,
        /// The field name.
        field: String,
    },
}

/// Turn a provider descriptor and the submitted fields into a
/// [`KeySubmission`] (specs/Account-Onboarding.md OB3/OB5): the method
/// `wanted` names (else the preferred one) must be a key-shaped method of a
/// coding plan; every field must be one the method declares; the secret field
/// becomes the key and the others its companions. Missing required fields
/// are left for [`ah_credentials::onboarding::onboard_key`] to refuse, with
/// the dashboard to find them at. One rule for the CLI and the REST endpoint.
pub fn key_submission(
    caps: &LoginCapabilitiesResponse,
    wanted: Option<&str>,
    label: Option<&str>,
    mut fields: BTreeMap<String, String>,
    probe: bool,
    replace: bool,
) -> Result<KeySubmission, SubmissionError> {
    let method = caps.onboarding_method(wanted).ok_or_else(|| SubmissionError::NoMethod {
        provider: caps.display_name.clone(),
        wanted: wanted.unwrap_or("preferred").to_string(),
    })?;
    if method.kind == OnboardingMethodKind::SetupToken {
        return Err(SubmissionError::MintsLocally {
            provider: caps.display_name.clone(),
            provider_key: caps.provider.clone(),
            method: method.label.clone(),
        });
    }
    let plan = KeyPlan::from_provider(&caps.provider)
        .filter(|_| method.kind == OnboardingMethodKind::ApiKey)
        .ok_or_else(|| SubmissionError::NotKeyShaped {
            provider: caps.display_name.clone(),
            method: method.label.clone(),
        })?;
    let mut api_key = String::new();
    let mut companions = BTreeMap::new();
    for field in &method.fields {
        if let Some(value) = fields.remove(&field.name) {
            if field.secret {
                api_key = value;
            } else {
                companions.insert(field.name.clone(), value);
            }
        }
    }
    if let Some(field) = fields.into_keys().next() {
        return Err(SubmissionError::UnknownField {
            provider: caps.display_name.clone(),
            field,
        });
    }
    Ok(KeySubmission {
        plan,
        label: label
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .unwrap_or(&caps.provider)
            .to_string(),
        api_key,
        companions,
        probe,
        replace,
    })
}

/// What a submission asks for, decided once for the CLI and the REST endpoint
/// (`specs/Account-Onboarding.md` OB3/OB5).
#[derive(Debug, Clone)]
pub enum SubmissionPlan {
    /// A key-shaped method: probe, then seal.
    Key(KeySubmission),
    /// The `setup_token` method. `token` is a pre-minted token pasted into the
    /// secret field, or `None` when the caller asks for one to be minted. Only
    /// the CLI mints: it runs `claude setup-token` on the operator's terminal
    /// and browser. The REST endpoint never starts the provider CLI
    /// (`specs/Hard-Credential-Enrollment-and-Transfer.md` section 1.5.2), so
    /// it stores a pasted token and refuses the rest with
    /// [`SubmissionError::MintsLocally`].
    SetupToken {
        /// The provider's display name.
        provider: String,
        /// The provider's canonical key.
        provider_key: String,
        /// The method's label.
        method: String,
        /// The account label.
        label: String,
        /// The pasted token, if any. `Debug` redacts it.
        token: Option<RedactedToken>,
        /// Whether a different token under the label may be replaced.
        replace: bool,
    },
}

impl SubmissionPlan {
    /// The refusal for a plan that needs a token minted on the operator's
    /// machine, which the REST endpoint never does. `None` when the plan
    /// carries what it needs (a key, or a pasted token).
    pub fn local_mint_refusal(&self) -> Option<SubmissionError> {
        match self {
            SubmissionPlan::SetupToken {
                provider,
                provider_key,
                method,
                token: None,
                ..
            } => Some(SubmissionError::MintsLocally {
                provider: provider.clone(),
                provider_key: provider_key.clone(),
                method: method.clone(),
            }),
            _ => None,
        }
    }
}

/// A token value whose `Debug` prints nothing of it.
#[derive(Clone)]
pub struct RedactedToken(String);

impl RedactedToken {
    /// The token text; the one place it leaves the wrapper.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for RedactedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// [`key_submission`] generalised to the setup-token method: the method
/// `wanted` names (else the preferred one) decides whether the submission is a
/// key to probe and seal or a setup token to store or mint. Login-shaped
/// methods that nothing drives yet (`cli_login`, `browser_session`) keep the
/// [`SubmissionError::NotKeyShaped`] refusal.
pub fn submission_plan(
    caps: &LoginCapabilitiesResponse,
    wanted: Option<&str>,
    label: Option<&str>,
    mut fields: BTreeMap<String, String>,
    probe: bool,
    replace: bool,
) -> Result<SubmissionPlan, SubmissionError> {
    let method = caps.onboarding_method(wanted).ok_or_else(|| SubmissionError::NoMethod {
        provider: caps.display_name.clone(),
        wanted: wanted.unwrap_or("preferred").to_string(),
    })?;
    if method.kind != OnboardingMethodKind::SetupToken {
        return key_submission(caps, wanted, label, fields, probe, replace)
            .map(SubmissionPlan::Key);
    }
    let secret = method.fields.iter().find(|field| field.secret).map(|field| field.name.clone());
    let token = secret.and_then(|name| fields.remove(&name));
    if let Some(field) = fields.into_keys().next() {
        return Err(SubmissionError::UnknownField {
            provider: caps.display_name.clone(),
            field,
        });
    }
    Ok(SubmissionPlan::SetupToken {
        provider: caps.display_name.clone(),
        provider_key: caps.provider.clone(),
        method: method.label.clone(),
        label: label
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .unwrap_or(&caps.provider)
            .to_string(),
        token: token.filter(|token| !token.trim().is_empty()).map(RedactedToken),
        replace,
    })
}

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
        // Moonshot's two products (specs/Account-Onboarding.md §"Provider
        // catalog"): the Kimi Code membership and the pay-as-you-go Kimi API
        // Platform. Each recipe carries its own console URL, so the key form
        // sends the operator to the right place to mint from.
        "kimi" => coding_plan_methods(ProviderFamily::KimiCode),
        "kimi-platform" => coding_plan_methods(ProviderFamily::Moonshot),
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
/// key, then each required companion, then each optional one, all pointing
/// at the recipe's first dashboard. The recipe's primary credential is always `StaticKey`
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
    // Optional companions (MiniMax's region), each limited to its values.
    fields.extend(
        recipe.optional_companions.iter().map(|companion| OnboardingField {
            name: companion.name.to_string(),
            label: companion_label(companion.name),
            required: false,
            secret: false,
            pattern: Some(format!("^({})$", companion.values.join("|"))),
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
        "region" => "Region (global or cn)".to_string(),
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
        "claude",
        "chatgpt",
        "gemini",
        "cursor",
        "grok",
        "kimi",
        "kimi-platform",
        "zai",
        "minimax",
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
        for key in ["kimi", "kimi-platform", "zai", "minimax"] {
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
        assert_eq!(onboarding_methods_for("kimi-platform")[0].fields.len(), 1);
        assert_eq!(onboarding_methods_for("zai")[0].fields.len(), 1);
    }

    /// Moonshot's two products are two providers, each pointing at its own
    /// console. Sending an operator with a Kimi Code membership key to
    /// `platform.moonshot.ai` (or the reverse) is how the key gets refused.
    #[test]
    #[serial_test::parallel(env)]
    fn the_two_kimi_providers_point_at_their_own_consoles() {
        let membership = onboarding_methods_for("kimi");
        let platform = onboarding_methods_for("kimi-platform");
        assert_eq!(
            membership[0].help_url.as_deref(),
            Some("https://www.kimi.com/code/console")
        );
        assert_eq!(
            platform[0].help_url.as_deref(),
            Some("https://platform.moonshot.ai")
        );
        assert_eq!(
            membership[0].fields[0].help_url.as_deref(),
            membership[0].help_url.as_deref(),
            "the key field points where the method does"
        );

        // And each submits as its own plan, so each is probed at its own
        // endpoint.
        let plan = |provider: &str| {
            key_submission(
                &super::super::login_capabilities_for(provider),
                None,
                None,
                fields(&[("api_key", "OB7MARKER-key")]),
                true,
                false,
            )
            .expect("a submission")
            .plan
        };
        assert_eq!(plan("kimi"), KeyPlan::Kimi);
        assert_eq!(plan("moonshot"), KeyPlan::KimiPlatform);
        assert_ne!(plan("kimi"), plan("kimi-platform"));
    }

    fn fields(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn key_submission_routes_the_secret_and_companions_by_the_descriptor() {
        let caps = super::super::login_capabilities_for("MiniMax");
        let sub = key_submission(
            &caps,
            None,
            None,
            fields(&[("api_key", "OB5MARKER-key"), ("group_id", "g-1")]),
            true,
            false,
        )
        .expect("a submission");
        assert_eq!(sub.plan, KeyPlan::Minimax);
        assert_eq!(sub.label, "minimax", "the provider key by default");
        assert_eq!(sub.api_key, "OB5MARKER-key");
        assert_eq!(sub.companions, fields(&[("group_id", "g-1")]));
        let china = key_submission(
            &caps,
            None,
            None,
            fields(&[("api_key", "k"), ("group_id", "g-1"), ("region", "cn")]),
            true,
            false,
        )
        .expect("the region is a declared optional companion");
        assert_eq!(
            china.companions,
            fields(&[("group_id", "g-1"), ("region", "cn")])
        );
        let region = caps
            .onboarding_method(None)
            .and_then(|method| method.fields.iter().find(|f| f.name == "region"))
            .expect("MiniMax declares its region");
        assert!(!region.required && !region.secret);
        assert_eq!(region.pattern.as_deref(), Some("^(global|cn)$"));
        assert!(
            !format!("{sub:?}").contains("OB5MARKER"),
            "Debug redacts the key"
        );

        let unknown = key_submission(&caps, None, None, fields(&[("token", "x")]), true, false)
            .expect_err("undeclared field");
        assert!(
            matches!(&unknown, SubmissionError::UnknownField { field, .. } if field == "token")
        );
        assert_eq!(unknown.to_string(), "MiniMax has no field 'token'");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn key_submission_refuses_login_shaped_and_absent_methods() {
        let claude = super::super::login_capabilities_for("claude");
        // The setup-token method is not a key either, but its refusal says
        // where a token comes from rather than "not driven yet".
        assert!(matches!(
            key_submission(&claude, None, None, BTreeMap::new(), true, false),
            Err(SubmissionError::MintsLocally { .. })
        ));
        let kimi = super::super::login_capabilities_for("kimi");
        assert!(matches!(
            key_submission(
                &kimi,
                Some("browser-session"),
                None,
                BTreeMap::new(),
                true,
                false
            ),
            Err(SubmissionError::NoMethod { .. })
        ));
        assert!(matches!(
            key_submission(
                &super::super::login_capabilities_for("unheard-of"),
                None,
                None,
                BTreeMap::new(),
                true,
                false
            ),
            Err(SubmissionError::NoMethod { .. })
        ));
    }

    /// Acceptance 4/8/9: the setup-token method has its own plan. A pasted
    /// token becomes a store plan, no token a mint plan that the REST endpoint
    /// refuses with a message of its own (never "do not drive yet"), and the
    /// login-shaped methods nothing drives keep the old refusal.
    #[test]
    #[serial_test::parallel(env)]
    fn submission_plan_separates_a_pasted_token_a_mint_and_the_undriven_methods() {
        let claude = super::super::login_capabilities_for("claude");
        let pasted = submission_plan(
            &claude,
            Some("setup-token"),
            Some(" work "),
            fields(&[("token", "sk-ant-oat01-PLANMARKER-token")]),
            true,
            true,
        )
        .expect("a plan");
        assert!(pasted.local_mint_refusal().is_none());
        match &pasted {
            SubmissionPlan::SetupToken {
                label,
                token,
                replace,
                ..
            } => {
                assert_eq!(label, "work");
                assert!(*replace);
                assert_eq!(
                    token.as_ref().map(RedactedToken::expose),
                    Some("sk-ant-oat01-PLANMARKER-token")
                );
            }
            other => panic!("expected a setup-token plan, got {other:?}"),
        }
        assert!(
            !format!("{pasted:?}").contains("PLANMARKER"),
            "Debug redacts the token"
        );

        let mint = submission_plan(&claude, None, None, BTreeMap::new(), true, false)
            .expect("the preferred method is the setup token");
        let refusal = mint.local_mint_refusal().expect("a mint is refused over REST");
        let message = refusal.to_string();
        assert!(
            message.contains("never starts") && message.contains("ah accounts add claude"),
            "{message}"
        );
        assert!(!message.contains("do not drive yet"), "{message}");

        let unknown = submission_plan(
            &claude,
            Some("setup-token"),
            None,
            fields(&[("api_key", "x")]),
            true,
            false,
        )
        .expect_err("undeclared field");
        assert!(matches!(unknown, SubmissionError::UnknownField { .. }));

        // cli_login and browser_session are still not driven.
        for (provider, method) in [("chatgpt", None), ("claude", Some("browser-session"))] {
            let refused = submission_plan(
                &super::super::login_capabilities_for(provider),
                method,
                None,
                BTreeMap::new(),
                true,
                false,
            )
            .expect_err("not driven");
            assert!(
                matches!(refused, SubmissionError::NotKeyShaped { .. })
                    && refused.to_string().contains("do not drive yet"),
                "{provider}: {refused}"
            );
        }

        // A key-shaped method still plans a key.
        let key = submission_plan(
            &super::super::login_capabilities_for("zai"),
            None,
            None,
            fields(&[("api_key", "k")]),
            true,
            false,
        )
        .expect("a plan");
        assert!(matches!(key, SubmissionPlan::Key(_)));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unknown_provider_offers_no_method() {
        assert!(onboarding_methods_for("unknown").is_empty());
    }
}
