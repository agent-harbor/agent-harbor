// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry-facing half of the account limits dashboard
//! (`specs/Account-Limits-Dashboard.md`; milestone AL1).
//!
//! The model lives in `ah-account-limits`, which must not depend on this
//! crate (it holds the login drivers). What needs the registry or the stored
//! credential stays here:
//!
//! * [`credential_shape_from_stored`]: the shape of a stored credential, from
//!   the same detection proxy-side auth switching uses
//!   ([`crate::provider_headers::credential_info_from_stored`]), for
//!   `ah_account_limits::limit_provider_for`;
//! * [`legacy_import`]: the one-time import of each account's
//!   `telemetry.rate_limits` snapshot and `plan_tier` from `accounts.toml`
//!   (spec § What happens to the `accounts.toml` snapshot). It only reads the
//!   registry; the daemon records its output
//!   (`ah_local_db::AccountLimitStore::record_import`). Until AL9 the existing
//!   writers keep writing `telemetry.rate_limits`, and nothing here changes
//!   them or `accounts.toml`.

use ah_account_limits::{
    CredentialAuth, CredentialFacts, CredentialFamily, CredentialKindFact, CredentialShape,
    LimitSource, ObservationId, ResetBasis, SignedInState, VerifyResultFact, WindowKind,
    WindowObservation, WindowStatus, WindowValues, account_id, limit_provider_for,
};
use ah_domain_types::AgentSoftware;

use crate::kind::CredentialKind;
use crate::provider_headers::{AuthMode, ProviderKind, credential_info_from_stored};
use crate::types::{Account, AccountRegistry, RateLimitInfo, VerifyResult};

/// `source_detail` of every imported observation: the registry file it came
/// from (a fixed name, never a path).
pub const LEGACY_SOURCE_DETAIL: &str = "accounts.toml";

/// The share of a window at which its status becomes `warning` (spec column
/// `status`: "≥ 80 %").
const WARNING_PERCENT: f64 = 80.0;
/// The share at which its status becomes `limited` ("≥ 100 %").
const LIMITED_PERCENT: f64 = 100.0;

/// The shape of a stored credential payload of `agent`, or `None` when it
/// presents no credential the proxy recognizes. Carries no secret: only the
/// upstream family and the authentication mode survive.
pub fn credential_shape_from_stored(
    agent: AgentSoftware,
    credentials: &serde_json::Value,
) -> Option<CredentialShape> {
    let (kind, info) = credential_info_from_stored(agent, credentials)?;
    Some(CredentialShape {
        family: match kind {
            ProviderKind::OpenAi => CredentialFamily::OpenAi,
            ProviderKind::Anthropic => CredentialFamily::Anthropic,
            ProviderKind::Google => CredentialFamily::Google,
            ProviderKind::GitHub => CredentialFamily::GitHub,
            ProviderKind::Cursor => CredentialFamily::Cursor,
            ProviderKind::OpenRouter => CredentialFamily::OpenRouter,
        },
        auth: match info.auth_mode {
            AuthMode::ApiKey => CredentialAuth::ApiKey,
            AuthMode::OAuthSubscription => CredentialAuth::OAuthSubscription,
            AuthMode::BearerToken => CredentialAuth::BearerToken,
        },
    })
}

/// The observations the one-time `accounts.toml` import records.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LegacyImport {
    /// One window observation per account with a `telemetry.rate_limits`
    /// snapshot.
    pub windows: Vec<WindowObservation>,
    /// One credential-facts row per account with a `plan_tier`.
    pub facts: Vec<CredentialFacts>,
}

/// The import of every account of `registry`, observed by `device_id`.
///
/// * Each `telemetry.rate_limits` becomes one observation with
///   `source = legacy_accounts_toml`, whose `window_kind` comes from
///   `window_seconds` (18 000 is `rolling_5h`, 604 800 `weekly`, anything
///   else or none `other`).
/// * Each `plan_tier` becomes a credential-facts row for this device.
///
/// Observation ids are derived from `(account_id, observed_at)`, so a re-run
/// over an unchanged registry produces the same ids and the store records
/// nothing new. The registry is only read.
pub fn legacy_import(registry: &AccountRegistry, device_id: &str) -> LegacyImport {
    let mut import = LegacyImport::default();
    for account in &registry.accounts {
        let id = account_id(account.agent, &account.name);
        if let Some(rate_limits) = &account.telemetry.rate_limits {
            import.windows.push(legacy_window(account, &id, rate_limits, device_id));
        }
        if let Some(facts) = legacy_facts(account, &id, device_id) {
            import.facts.push(facts);
        }
    }
    import
}

/// The credential shape the registry metadata implies, without reading the
/// stored credential (the import must not decrypt anything). Only a static
/// key is distinguishable this way: it is an API key. Every other kind is the
/// agent's usual subscription credential. The REST listing (milestone AL3)
/// uses it for an account no observation names a limit provider for yet.
pub fn registry_shape(account: &Account) -> Option<CredentialShape> {
    let family = match account.agent {
        AgentSoftware::Claude => CredentialFamily::Anthropic,
        AgentSoftware::Codex => CredentialFamily::OpenAi,
        AgentSoftware::Gemini => CredentialFamily::Google,
        _ => return None,
    };
    match account.credential_kind? {
        CredentialKind::StaticKey => Some(CredentialShape {
            family,
            auth: CredentialAuth::ApiKey,
        }),
        CredentialKind::LongLivedIssuedToken
        | CredentialKind::RotatingToken
        | CredentialKind::BrowserSession => None,
    }
}

/// `used_percent` of a snapshot: the provider's percentage when it gave one,
/// else derived from the counts.
fn legacy_used_percent(rate_limits: &RateLimitInfo) -> Option<f64> {
    if let Some(percent) = rate_limits.usage_percent {
        return Some(f64::from(percent));
    }
    let limit = rate_limits.requests_limit.filter(|limit| *limit > 0)?;
    let used = rate_limits.requests_used()?;
    Some(used as f64 / limit as f64 * 100.0)
}

/// The status a snapshot implies: `limited` at 100 % or with nothing
/// remaining, `warning` at 80 %, `ok` below, `unknown` without a share.
fn legacy_status(rate_limits: &RateLimitInfo, used_percent: Option<f64>) -> WindowStatus {
    if rate_limits.requests_remaining == Some(0) {
        return WindowStatus::Limited;
    }
    match used_percent {
        Some(percent) if percent >= LIMITED_PERCENT => WindowStatus::Limited,
        Some(percent) if percent >= WARNING_PERCENT => WindowStatus::Warning,
        Some(_) => WindowStatus::Ok,
        None => WindowStatus::Unknown,
    }
}

fn legacy_window(
    account: &Account,
    account_id: &str,
    rate_limits: &RateLimitInfo,
    device_id: &str,
) -> WindowObservation {
    let observed_at_ms = rate_limits.observed_at.timestamp_millis();
    let window_seconds = rate_limits.window_seconds.map(i64::from);
    let used_percent = legacy_used_percent(rate_limits);
    let seed = format!("legacy_accounts_toml/window\0{account_id}\0{observed_at_ms}");
    WindowObservation {
        values: WindowValues {
            account_id: account_id.to_string(),
            agent: account.agent.cli_arg().to_string(),
            limit_provider: limit_provider_for(account.agent, registry_shape(account)),
            window_kind: WindowKind::for_legacy_window_seconds(window_seconds),
            scope: String::new(),
            label: None,
            used_percent,
            used: rate_limits.requests_used().map(|used| used as f64),
            limit_value: rate_limits.requests_limit.map(|limit| limit as f64),
            // The snapshot does not say whether it counted requests or
            // messages, so the unit is left unknown rather than guessed.
            unit: None,
            status: legacy_status(rate_limits, used_percent),
            reset_at_ms: rate_limits.reset_at.map(|reset| reset.timestamp_millis()),
            window_seconds: window_seconds.filter(|seconds| *seconds > 0),
            observed_at_ms,
            source: LimitSource::LegacyAccountsToml,
            source_detail: Some(LEGACY_SOURCE_DETAIL.to_string()),
            device_id: device_id.to_string(),
            observation_id: ObservationId::derived(observed_at_ms, seed.as_bytes()),
        },
        observed_at_raw_ms: observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

fn legacy_facts(account: &Account, account_id: &str, device_id: &str) -> Option<CredentialFacts> {
    let telemetry = &account.telemetry;
    let plan_tier = telemetry.plan_tier.clone()?;
    // The newest time the snapshot speaks for; deterministic for an
    // unchanged registry, so a re-run derives the same id.
    let observed_at = telemetry
        .rate_limits
        .as_ref()
        .map(|rate_limits| rate_limits.observed_at)
        .or(telemetry.last_verified)
        .unwrap_or(account.last_used);
    let observed_at_ms = observed_at.timestamp_millis();
    let seed = format!("legacy_accounts_toml/facts\0{account_id}\0{observed_at_ms}");
    Some(CredentialFacts {
        account_id: account_id.to_string(),
        device_id: device_id.to_string(),
        signed_in: SignedInState::Unknown,
        credential_kind: account.credential_kind.map(|kind| match kind {
            CredentialKind::StaticKey => CredentialKindFact::StaticKey,
            CredentialKind::LongLivedIssuedToken => CredentialKindFact::LongLivedIssuedToken,
            CredentialKind::RotatingToken => CredentialKindFact::RotatingToken,
            CredentialKind::BrowserSession => CredentialKindFact::BrowserSession,
        }),
        access_expires_at_ms: None,
        refresh_expires_at_ms: None,
        issued_token_expires_at_ms: None,
        session_expires_at_ms: None,
        plan_tier: Some(plan_tier),
        last_verified_at_ms: telemetry.last_verified.map(|at| at.timestamp_millis()),
        last_verify_result: telemetry.last_verify_result.as_ref().map(|result| match result {
            VerifyResult::Success => VerifyResultFact::Success,
            VerifyResult::Expired => VerifyResultFact::Expired,
            VerifyResult::Invalid => VerifyResultFact::Invalid,
            VerifyResult::Error => VerifyResultFact::Error,
            VerifyResult::Skipped => VerifyResultFact::Skipped,
        }),
        refresh_urgency: None,
        factors: Vec::new(),
        observed_at_ms,
        source: LimitSource::LegacyAccountsToml,
        observation_id: ObservationId::derived(observed_at_ms, seed.as_bytes()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_account_limits::LimitProvider;
    use chrono::{TimeZone, Utc};

    fn account(agent: AgentSoftware, name: &str) -> Account {
        let mut account = Account::new(name.to_string(), agent);
        account.last_used = Utc.timestamp_millis_opt(1_700_000_000_000).unwrap();
        account
    }

    #[test]
    fn credential_shapes_follow_the_proxy_detection() {
        let oauth = serde_json::json!({"claudeAiOauth": {"accessToken": "fixture-oauth"}});
        assert_eq!(
            credential_shape_from_stored(AgentSoftware::Claude, &oauth),
            Some(CredentialShape {
                family: CredentialFamily::Anthropic,
                auth: CredentialAuth::OAuthSubscription,
            })
        );
        let api_key = serde_json::json!({"ANTHROPIC_API_KEY": "fixture-api-key"});
        let shape = credential_shape_from_stored(AgentSoftware::Claude, &api_key);
        assert_eq!(
            limit_provider_for(AgentSoftware::Claude, shape),
            LimitProvider::AnthropicApi
        );
        assert_eq!(
            credential_shape_from_stored(AgentSoftware::Claude, &serde_json::json!({})),
            None
        );
    }

    #[test]
    fn legacy_snapshot_maps_counts_status_and_ids() {
        let mut registry = AccountRegistry::new();
        let mut a = account(AgentSoftware::Claude, "work-a");
        a.telemetry.rate_limits = Some(RateLimitInfo {
            requests_used: Some(45),
            requests_limit: Some(50),
            window_seconds: Some(18_000),
            observed_at: Utc.timestamp_millis_opt(1_700_000_100_000).unwrap(),
            reset_at: Some(Utc.timestamp_millis_opt(1_700_010_000_000).unwrap()),
            ..RateLimitInfo::default()
        });
        a.telemetry.plan_tier = Some("max".into());
        let mut b = account(AgentSoftware::Codex, "team-1");
        b.credential_kind = Some(CredentialKind::StaticKey);
        b.telemetry.rate_limits = Some(RateLimitInfo {
            requests_remaining: Some(0),
            observed_at: Utc.timestamp_millis_opt(1_700_000_200_000).unwrap(),
            ..RateLimitInfo::default()
        });
        registry.add_account(a);
        registry.add_account(b);
        registry.add_account(account(AgentSoftware::Gemini, "idle"));

        let import = legacy_import(&registry, "dev-a");
        assert_eq!(import.windows.len(), 2, "the idle account has no snapshot");
        assert_eq!(import.facts.len(), 1, "only work-a has a plan tier");

        let first = &import.windows[0].values;
        assert_eq!(first.account_id, "claude:work-a");
        assert_eq!(first.window_kind, WindowKind::Rolling5h);
        assert_eq!(first.used_percent, Some(90.0));
        assert_eq!(first.status, WindowStatus::Warning);
        assert_eq!(first.limit_provider, LimitProvider::Anthropic);
        assert_eq!(first.source, LimitSource::LegacyAccountsToml);

        let second = &import.windows[1].values;
        assert_eq!(second.window_kind, WindowKind::Other);
        assert_eq!(second.status, WindowStatus::Limited);
        assert_eq!(
            second.limit_provider,
            LimitProvider::OpenAiApi,
            "a static key is an API key"
        );

        assert_eq!(import.facts[0].plan_tier.as_deref(), Some("max"));
        assert_eq!(import.facts[0].observed_at_ms, first.observed_at_ms);

        // Deterministic: the same registry gives the same ids.
        assert_eq!(legacy_import(&registry, "dev-a"), import);
    }
}
