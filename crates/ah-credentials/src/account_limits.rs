// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry-facing half of the account limits dashboard
//! (`specs/Account-Limits-Dashboard.md`; milestones AL1, AL6 and AL9).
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
//!   (`ah_local_db::AccountLimitStore::record_import`) and then removes the
//!   recorded snapshots from `accounts.toml` ([`clear_imported_snapshots`]),
//!   so a saved registry has no `rate-limits` table once imported (AL9);
//! * [`usage_record_observations`]: the store observations of one browser
//!   usage reading (`ah credentials refresh-usage`), one per window
//!   (milestone AL9);
//! * [`snapshot`]: the per-window inputs selection, the M11 planner, the
//!   proxy's cached reset fallback, the session cost report and
//!   `ah credentials verify --json` read ([`LimitSnapshotSource`], AL9);
//! * [`facts`]: the credential expiry facts derived from local metadata
//!   (milestone AL6), [`facts::derive_credential_facts`];
//! * [`account_ref`]: the [`ah_account_limits::AccountRef`] a collector is
//!   handed, built from the registry with no refresh token
//!   ([`account_ref_for`], milestone AL10).

use ah_account_limits::{
    CredentialAuth, CredentialFacts, CredentialFamily, CredentialShape, HeaderFamily, HeaderWindow,
    LimitProvider, ObservationId, ObservedAccount, ResetBasis, SignedInState, WindowObservation,
    WindowStatus, WindowValues, account_id, limit_provider_for,
};
use ah_domain_types::AgentSoftware;

use crate::config::CredentialsConfig;
use crate::kind::CredentialKind;
use crate::provider_headers::{AuthMode, ProviderKind, credential_info_from_stored};
use crate::types::{Account, AccountRegistry, RateLimitInfo, UsageRecord};

pub mod account_ref;
pub mod facts;
pub mod snapshot;
pub mod view;

/// The window kinds [`LimitSnapshotSource`] is keyed by, and the sources an
/// observation names, for callers that do not depend on `ah-account-limits`
/// themselves.
pub use ah_account_limits::{LimitSource, WindowKind};
pub use snapshot::{
    AccountLimits, InMemoryLimitSnapshots, LimitSnapshotSource, StoreLimitSnapshots,
    rate_limit_info_from_window,
};

pub use account_ref::{AccountRefUnavailable, account_ref_for};
pub use facts::{
    BrowserSessionMetadata, CredentialMetadata, MAX_COOKIE_ORIGINS, StoredCookieSummary,
    StoredCredentialMetadata, derive_credential_facts, derive_registry_credential_facts,
    read_credential_metadata, read_factor_metadata, same_facts,
};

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
            ProviderKind::Amp => CredentialFamily::Amp,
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

/// The limit provider of `account` read from its **stored** credential, for
/// an account whose registry metadata cannot imply one.
///
/// [`registry_shape`] knows only the three agents that front one provider
/// each. An agent that fronts several (OpenCode, Goose) resolves to
/// [`LimitProvider::Unknown`] from metadata alone, so a freshly added
/// coding-plan account — a sealed Z.ai, MiniMax or Kimi API Platform key —
/// would be listed as "no limit source" until its first collection recorded
/// a window, with no Refresh button to ask for one. That is a rendering
/// gap, not a fact about the account: the stored payload names the provider
/// from the moment the key is sealed.
///
/// So the REST listing (milestone AL3) falls back to this, which is
/// [`account_ref::account_ref_for`]'s own answer — the same function the
/// collectors are driven by, so a row can never name a provider no collector
/// would serve. Only the enum is returned: the payload is parsed in memory,
/// its bytes are wiped when dropped, and no header, token or error text
/// leaves this call. `None` for an encrypted or unreadable account, for one
/// whose payload names no provider (the Kimi Code membership, whose member no
/// collector reads), and for [`LimitProvider::Unknown`] itself, so the caller
/// keeps whatever it already had.
pub async fn stored_limit_provider(
    config: &crate::config::CredentialsConfig,
    account: &Account,
) -> Option<LimitProvider> {
    match account_ref::account_ref_for(config, account).await {
        Ok(reference) if reference.limit_provider != LimitProvider::Unknown => {
            Some(reference.limit_provider)
        }
        _ => None,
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
    let seed = format!("legacy_accounts_toml/window\0{account_id}\0{observed_at_ms}");
    counted_window(
        account,
        rate_limits,
        CountedWindow {
            window_kind: WindowKind::for_legacy_window_seconds(
                rate_limits.window_seconds.map(i64::from),
            ),
            scope: String::new(),
            label: None,
            // The snapshot does not say whether it counted requests or
            // messages, so the unit is left unknown rather than guessed.
            unit: None,
        },
        ObservationOrigin {
            source: LimitSource::LegacyAccountsToml,
            source_detail: Some(LEGACY_SOURCE_DETAIL.to_string()),
            device_id,
            observation_id: ObservationId::derived(observed_at_ms, seed.as_bytes()),
        },
    )
}

/// Which window a counted reading is, and what it counted.
struct CountedWindow {
    window_kind: WindowKind,
    scope: String,
    label: Option<String>,
    unit: Option<String>,
}

/// Who observed a reading, how, and under which id.
struct ObservationOrigin<'a> {
    source: LimitSource,
    source_detail: Option<String>,
    device_id: &'a str,
    observation_id: ObservationId,
}

/// The observation of one window from a counted reading (used, limit,
/// remaining, reset), as the legacy snapshot and the browser usage readings
/// give it: `used_percent` is the provider's percentage, else derived from
/// the counts, and the status follows from it.
fn counted_window(
    account: &Account,
    reading: &RateLimitInfo,
    window: CountedWindow,
    origin: ObservationOrigin<'_>,
) -> WindowObservation {
    let observed_at_ms = reading.observed_at.timestamp_millis();
    let used_percent = legacy_used_percent(reading);
    WindowObservation {
        values: WindowValues {
            account_id: account_id(account.agent, &account.name),
            agent: account.agent.cli_arg().to_string(),
            limit_provider: limit_provider_for(account.agent, registry_shape(account)),
            window_kind: window.window_kind,
            scope: window.scope,
            label: window.label,
            used_percent,
            used: reading.requests_used().map(|used| used as f64),
            limit_value: reading.requests_limit.map(|limit| limit as f64),
            unit: window.unit,
            status: legacy_status(reading, used_percent),
            reset_at_ms: reading.reset_at.map(|reset| reset.timestamp_millis()),
            window_seconds: reading.window_seconds.map(i64::from).filter(|seconds| *seconds > 0),
            observed_at_ms,
            source: origin.source,
            source_detail: origin.source_detail,
            device_id: origin.device_id.to_string(),
            observation_id: origin.observation_id,
        },
        observed_at_raw_ms: observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

/// The store observation of the window `kind`/`scope` of `account`, read as
/// `reading` (counts, reset, length; the shape [`LimitSnapshotSource`]
/// returns), observed by `device_id` from `source`. The id is derived from
/// the account, the window and `reading.observed_at`, so recording it twice
/// records it once. Fixtures that seed the store with per-window values use
/// it.
pub fn rate_limit_observation(
    account: &Account,
    kind: WindowKind,
    scope: &str,
    reading: &RateLimitInfo,
    source: LimitSource,
    device_id: &str,
) -> WindowObservation {
    let id = account_id(account.agent, &account.name);
    let observed_at_ms = reading.observed_at.timestamp_millis();
    let seed = format!("{source}/window\0{id}\0{kind}\0{scope}\0{observed_at_ms}");
    counted_window(
        account,
        reading,
        CountedWindow {
            window_kind: kind,
            scope: scope.to_string(),
            label: None,
            unit: None,
        },
        ObservationOrigin {
            source,
            source_detail: None,
            device_id,
            observation_id: ObservationId::derived(observed_at_ms, seed.as_bytes()),
        },
    )
}

/// The store observations of the limit windows a verification probe's
/// response reported for `account` (`AccountHealthResult::limit_windows`;
/// `ah credentials verify`, milestone AL9), observed by `device_id` at
/// `observed_at_ms`, with `source = provider_api` and `source_detail` the
/// header family. The limit provider follows from the family the window was
/// read from (the API-key families are API limits, the unified and Codex
/// families subscription limits).
pub fn probe_observations(
    account: &Account,
    windows: &[HeaderWindow],
    device_id: &str,
    observed_at_ms: i64,
) -> Vec<WindowObservation> {
    windows
        .iter()
        .map(|window| {
            let limit_provider = match window.family {
                HeaderFamily::AnthropicUnified => LimitProvider::Anthropic,
                HeaderFamily::AnthropicApi => LimitProvider::AnthropicApi,
                HeaderFamily::Codex | HeaderFamily::CodexCredits => LimitProvider::OpenAiChatgpt,
                HeaderFamily::OpenAiRateLimit => {
                    limit_provider_for(account.agent, registry_shape(account))
                }
            };
            let observed = ObservedAccount {
                account_id: account_id(account.agent, &account.name),
                agent: account.agent.cli_arg().to_string(),
                limit_provider,
            };
            let mut observation =
                window.clone().into_observation(&observed, device_id, observed_at_ms);
            observation.values.source = LimitSource::ProviderApi;
            observation
        })
        .collect()
}

/// The store observations of one browser usage reading of `account`
/// (`ah credentials refresh-usage`; spec § What happens to the
/// `accounts.toml` snapshot, "Writers move (AL9)"), observed by `device_id`,
/// with `source = browser_page` and `source_detail` the page or endpoint.
///
/// One observation per window: each entry of [`UsageRecord::windows`] when
/// the reading lists them (one per meter of the usage page), else the
/// reading's one top-level window. A window's kind comes from its length
/// (18 000 s is `rolling_5h`, 604 800 s `weekly`, anything else `other`);
/// windows are never summed or merged. The ids are derived from the account,
/// window, scope and observation time, so recording the same reading twice
/// records it once.
pub fn usage_record_observations(
    account: &Account,
    record: &UsageRecord,
    device_id: &str,
    source_detail: Option<&str>,
) -> Vec<WindowObservation> {
    let readings: Vec<(String, Option<String>, RateLimitInfo)> = if record.windows.is_empty() {
        vec![(
            String::new(),
            None,
            RateLimitInfo::from_usage_record(record),
        )]
    } else {
        record
            .windows
            .iter()
            .map(|window| {
                let single = UsageRecord {
                    messages_used: window.messages_used,
                    messages_limit: window.messages_limit,
                    window_seconds: window.window_seconds,
                    window_reset_at: window.window_reset_at,
                    observed_at: record.observed_at,
                    available_resets: record.available_resets,
                    reset_expiries: record.reset_expiries.clone(),
                    ..UsageRecord::default()
                };
                (
                    window.scope.trim().to_ascii_lowercase(),
                    window.label.clone().filter(|label| !label.trim().is_empty()),
                    RateLimitInfo::from_usage_record(&single),
                )
            })
            .collect()
    };
    let id = account_id(account.agent, &account.name);
    readings
        .into_iter()
        .map(|(scope, label, reading)| {
            let window_kind =
                WindowKind::for_legacy_window_seconds(reading.window_seconds.map(i64::from));
            let observed_at_ms = reading.observed_at.timestamp_millis();
            let seed =
                format!("browser_page/window\0{id}\0{window_kind}\0{scope}\0{observed_at_ms}");
            counted_window(
                account,
                &reading,
                CountedWindow {
                    window_kind,
                    scope,
                    label,
                    unit: Some("messages".to_string()),
                },
                ObservationOrigin {
                    source: LimitSource::BrowserPage,
                    source_detail: source_detail.map(str::to_string),
                    device_id,
                    observation_id: ObservationId::derived(observed_at_ms, seed.as_bytes()),
                },
            )
        })
        .collect()
}

/// Remove from `accounts.toml` the usage snapshots `import` recorded
/// (spec § What happens to the `accounts.toml` snapshot: "After the import,
/// `save_registry` writes it as absent"; milestone AL9). Returns how many
/// accounts changed.
///
/// Only a snapshot whose `observed_at` is the one imported is cleared, so a
/// snapshot written after the import was read is kept for the next import,
/// and a re-run clears nothing (the function is idempotent).
///
/// The daemon runs this unattended while other processes (`ah agent start`,
/// the credential automation) save the registry, so it edits the file under
/// the registry lock for the whole read-modify-publish window and removes
/// only the `rate-limits` tables ([`crate::storage::edit_registry_document`]):
/// every other byte, including comments and fields this build does not know,
/// is kept, and a concurrent save is never overwritten by a stale copy.
/// Nothing is written when nothing changes.
pub async fn clear_imported_snapshots(
    config: &CredentialsConfig,
    import: &LegacyImport,
) -> crate::Result<usize> {
    if import.windows.is_empty() {
        return Ok(0);
    }
    let cleared = crate::storage::edit_registry_document(config, |registry, document| {
        let mut cleared = 0;
        for (index, account) in registry.accounts.iter().enumerate() {
            let id = account_id(account.agent, &account.name);
            let imported = account.telemetry.rate_limits.as_ref().is_some_and(|snapshot| {
                let observed_at_ms = snapshot.observed_at.timestamp_millis();
                import.windows.iter().any(|window| {
                    window.values.account_id == id && window.values.observed_at_ms == observed_at_ms
                })
            });
            if imported && remove_rate_limits_table(document, index) {
                cleared += 1;
            }
        }
        cleared
    })
    .await?;
    Ok(cleared.unwrap_or(0))
}

/// Remove `telemetry.rate-limits` from the `index`-th account of the
/// `accounts.toml` document, whether the accounts are written as
/// `[[accounts]]` tables or as an inline array. Whether it was there.
fn remove_rate_limits_table(document: &mut toml_edit::Document, index: usize) -> bool {
    use toml_edit::{Item, TableLike, Value};
    let account: Option<&mut dyn TableLike> = match document.get_mut("accounts") {
        Some(Item::ArrayOfTables(tables)) => {
            tables.get_mut(index).map(|table| table as &mut dyn TableLike)
        }
        Some(Item::Value(Value::Array(array))) => array
            .get_mut(index)
            .and_then(Value::as_inline_table_mut)
            .map(|table| table as &mut dyn TableLike),
        _ => None,
    };
    account
        .and_then(|account| account.get_mut("telemetry"))
        .and_then(Item::as_table_like_mut)
        .and_then(|telemetry| telemetry.remove("rate-limits"))
        .is_some()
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
        credential_kind: account.credential_kind.map(facts::kind_fact),
        access_expires_at_ms: None,
        refresh_expires_at_ms: None,
        issued_token_expires_at_ms: None,
        session_expires_at_ms: None,
        plan_tier: Some(plan_tier),
        last_verified_at_ms: telemetry.last_verified.map(|at| at.timestamp_millis()),
        last_verify_result: telemetry.last_verify_result.as_ref().map(facts::verify_result_fact),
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

    /// A reading that lists its meters records one observation per meter,
    /// each with its own counts, kind, scope and reset; nothing is summed
    /// or merged (issue: usage observations merge the 5-hour and weekly
    /// windows into one record).
    #[test]
    fn usage_record_observations_keep_every_meter_apart() {
        use crate::types::{UsageRecord, UsageWindow};
        let observed_at = Utc.timestamp_millis_opt(1_700_000_000_000).unwrap();
        let session_reset = Utc.timestamp_millis_opt(1_700_010_000_000).unwrap();
        let weekly_reset = Utc.timestamp_millis_opt(1_700_400_000_000).unwrap();
        let a = account(AgentSoftware::Claude, "work-a");
        let record = UsageRecord {
            messages_used: 12,
            messages_limit: Some(45),
            window_seconds: 18_000,
            window_reset_at: Some(session_reset),
            observed_at,
            windows: vec![
                UsageWindow {
                    scope: String::new(),
                    label: Some("session".into()),
                    messages_used: 12,
                    messages_limit: Some(45),
                    window_seconds: 18_000,
                    window_reset_at: Some(session_reset),
                },
                UsageWindow {
                    scope: String::new(),
                    label: Some("weekly".into()),
                    messages_used: 950,
                    messages_limit: Some(1000),
                    window_seconds: 604_800,
                    window_reset_at: Some(weekly_reset),
                },
                UsageWindow {
                    scope: "Opus".into(),
                    label: None,
                    messages_used: 200,
                    messages_limit: Some(200),
                    window_seconds: 604_800,
                    window_reset_at: Some(weekly_reset),
                },
            ],
            ..UsageRecord::default()
        };
        let observations = usage_record_observations(&a, &record, "dev-a", Some("/settings/usage"));
        let summary: Vec<_> = observations
            .iter()
            .map(|o| {
                let v = &o.values;
                (
                    v.window_kind,
                    v.scope.as_str(),
                    v.used,
                    v.limit_value,
                    v.status,
                    v.reset_at_ms,
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    WindowKind::Rolling5h,
                    "",
                    Some(12.0),
                    Some(45.0),
                    WindowStatus::Ok,
                    Some(1_700_010_000_000)
                ),
                (
                    WindowKind::Weekly,
                    "",
                    Some(950.0),
                    Some(1000.0),
                    WindowStatus::Warning,
                    Some(1_700_400_000_000)
                ),
                (
                    WindowKind::Weekly,
                    "opus",
                    Some(200.0),
                    Some(200.0),
                    WindowStatus::Limited,
                    Some(1_700_400_000_000)
                ),
            ]
        );
        for observation in &observations {
            assert_eq!(observation.values.account_id, "claude:work-a");
            assert_eq!(observation.values.source, LimitSource::BrowserPage);
            assert_eq!(
                observation.values.source_detail.as_deref(),
                Some("/settings/usage")
            );
            assert_eq!(observation.values.unit.as_deref(), Some("messages"));
            assert_eq!(observation.values.observed_at_ms, 1_700_000_000_000);
        }
        assert_eq!(observations[0].values.label.as_deref(), Some("session"));
        // Distinct windows get distinct ids; the same reading, the same ids.
        assert_ne!(
            observations[0].values.observation_id,
            observations[1].values.observation_id
        );
        assert_eq!(
            usage_record_observations(&a, &record, "dev-a", Some("/settings/usage")),
            observations
        );

        // A reading without meters is its one top-level window.
        let single = UsageRecord {
            windows: Vec::new(),
            ..record
        };
        let observations = usage_record_observations(&a, &single, "dev-a", None);
        assert_eq!(observations.len(), 1);
        assert_eq!(observations[0].values.window_kind, WindowKind::Rolling5h);
        assert_eq!(observations[0].values.used, Some(12.0));
        assert_eq!(observations[0].values.scope, "");
    }

    /// A verification probe's header windows become `provider_api`
    /// observations whose limit provider follows the header family.
    #[test]
    fn probe_observations_name_the_family_provider() {
        let a = account(AgentSoftware::Claude, "work-a");
        let windows = ah_account_limits::parse_limit_headers(
            LimitProvider::AnthropicApi,
            [
                ("anthropic-ratelimit-requests-limit", "100"),
                ("anthropic-ratelimit-requests-remaining", "42"),
            ],
            1_700_000_000_000,
        );
        let observations = probe_observations(&a, &windows, "dev-a", 1_700_000_000_000);
        assert_eq!(observations.len(), 1);
        let values = &observations[0].values;
        assert_eq!(values.source, LimitSource::ProviderApi);
        assert_eq!(values.limit_provider, LimitProvider::AnthropicApi);
        assert_eq!(values.window_kind, WindowKind::PerMinute);
        assert_eq!(values.scope, "requests");
        assert_eq!(values.used, Some(58.0));
        assert_eq!(values.source_detail.as_deref(), Some("anthropic-ratelimit"));
    }
}
