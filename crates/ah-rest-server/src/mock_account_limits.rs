// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock-control routes for the account limits dashboard's WebUI e2e
//! (`specs/Account-Limits-Dashboard.md`, milestone AL5).
//!
//! Mounted only on the mock server (when [`AppState::mock_control_state`] is
//! set, as `mock_dependencies` does), next to the `/__mock__/*` routes of
//! [`crate::mock_control`]. Unlike those, these need the application state,
//! because the dashboard is served by the **real** handlers
//! (`handlers::account_limits`) over the mock server's real database:
//!
//! * `POST /__mock__/account-limits` writes window observations, credential
//!   facts and collector bookkeeping through [`AccountLimitStore`], exactly as
//!   the proxy and collectors do. Writes made while a page is subscribed are
//!   announced on the store's change notification, so the real SSE stream
//!   sends `window_updated` / `credentials_updated` for them.
//!   Its `registry` list adds accounts to the mock's credential registry
//!   (the `mock_server` binary gives it one in a temporary directory), with
//!   the real `ah_credentials::storage`: a daemon lists only its registry's
//!   accounts, and the Credentials page (AL7) reads them through the
//!   production `RegistryCredentialsProvider`.
//!   Its `refresh` object scripts manual refresh (AL11b): it writes an
//!   invented credential for each scripted registry account and installs a
//!   real [`AccountLimitsScheduler`] into the server's
//!   [`crate::account_limits::manual::ManualRefresh`], over the production
//!   [`RegistryAccountSource`] and one in-process collector,
//!   [`ScriptedUsageCollector`], that answers from the script. The refresh
//!   routes, their `202`/`409` decisions (backoff, host cap, no collector, a
//!   missing credential) and the `refresh_started` / `refresh_finished`
//!   events are then the daemon's own; only the provider call is scripted.
//! * `DELETE /__mock__/account-limits` removes every account limits row of
//!   the default organization, empties the registry and its stored
//!   credentials, and removes the refresh scheduler, so a spec starts from
//!   nothing.
//! * `POST /__mock__/ui-login-code` mints a single-use WebUI login code, which
//!   the browser redeems through the real `GET /api/v1/auth/ui-login`. On a
//!   real daemon only the attested control socket mints (`ah webui --open`);
//!   the mock has no control socket, and this route is the stand-in that lets
//!   a proxied browser request carry an authenticated principal (the
//!   `ah_ui_session` cookie) without weakening the data-endpoint gate itself.
//!
//! The gate is the mock control state itself: only `MockServerDependencies`
//! (the `mock_server` binary and tests) sets it, and `DefaultServerDependencies`,
//! which the daemon and every real server use, never does. A real server
//! answers `404` to all three routes, signed in or not
//! (`e2e_mock_account_limits_routes_are_absent_from_the_real_server` in
//! `tests/account_limits_api.rs`).
//!
//! Everything is written to the default organization, the organization the
//! data-endpoint middleware scopes a signed-in single-user WebUI to
//! (`crate::data_auth`).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_account_limits::{
    AccountLimitCollector, AccountRef, CollectContext, CollectError, CollectedLimits, CollectorId,
    CollectorOutcome, CollectorRank, CredentialFacts, LimitSource, ObservationId, ResetBasis,
    WindowKind, WindowObservation, WindowStatus, WindowValues,
};
use ah_config_types::account_limits::AccountLimitsSettings;
use ah_local_db::{AccountLimitStore, CollectorStateRow, TenantContext};
use async_trait::async_trait;
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, Serialize};

use crate::account_limits::scheduler::{
    AccountLimitsScheduler, DatabaseSessionActivity, RandomJitter, RegistryAccountSource,
    SchedulerDeps, SystemClock,
};
use crate::data_auth::UiCredentialKind;
use crate::state::AppState;

/// The scripted collector's id, the `collector` a spec seeds bookkeeping for
/// (a backoff, say) so that the real `prepare_refresh` refuses on it.
pub const SCRIPTED_COLLECTOR_ID: &str = "mock.usage_api";

/// The host the scripted collector's calls count against (the per-host cap).
const SCRIPTED_COLLECTOR_HOST: &str = "usage.mock.invalid";

/// The device the mock's refresh scheduler records as.
const MOCK_DEVICE_ID: &str = "mock-device";

/// The longest scripted call, so that a spec cannot wedge a refresh.
const MAX_CALL_DELAY_MS: u64 = 10_000;

/// The tables a reset clears, children of nothing (no foreign keys between them).
const ACCOUNT_LIMIT_TABLES: [&str; 4] = [
    "account_limit_windows",
    "account_limit_observations",
    "account_credential_facts",
    "account_limit_collector_state",
];

/// One collector's bookkeeping to seed (`account_limit_collector_state`).
#[derive(Debug, Deserialize)]
pub struct CollectorSeed {
    pub account_id: String,
    pub collector: String,
    #[serde(default)]
    pub next_due_at_ms: Option<i64>,
    #[serde(default)]
    pub last_attempt_at_ms: Option<i64>,
    #[serde(default)]
    pub last_success_at_ms: Option<i64>,
    #[serde(default)]
    pub consecutive_failures: i64,
    #[serde(default)]
    pub backoff_until_ms: Option<i64>,
    #[serde(default)]
    pub last_outcome: Option<CollectorOutcome>,
}

/// `POST /__mock__/account-limits`.
///
/// `windows` are [`WindowValues`] and `credentials` are [`CredentialFacts`],
/// in their wire spelling, each with an optional `observation_id` (a fresh
/// ULID when absent, so a spec need not generate one).
#[derive(Debug, Default, Deserialize)]
pub struct AccountLimitsSeed {
    #[serde(default)]
    pub windows: Vec<serde_json::Value>,
    #[serde(default)]
    pub credentials: Vec<serde_json::Value>,
    #[serde(default)]
    pub collectors: Vec<CollectorSeed>,
    /// Accounts to add to the mock's credential registry (AL7), when it has
    /// one; an account already listed is left as it is.
    #[serde(default)]
    pub registry: Vec<RegistryAccountSeed>,
    /// Script manual refresh (AL11b); see the module documentation.
    #[serde(default)]
    pub refresh: Option<RefreshScriptSeed>,
}

/// `refresh` of `POST /__mock__/account-limits`: what the mock collector
/// answers for which registry account. An account of the registry that is
/// not scripted has no stored credential, so a refresh of it is refused as
/// the daemon refuses one (`credential_unavailable`, `credential_missing`).
#[derive(Debug, Default, Deserialize)]
pub struct RefreshScriptSeed {
    /// Per registry account id (`claude:work-a`, Claude accounts only), the
    /// collector's answers in order; the last one repeats.
    #[serde(default)]
    pub answers: BTreeMap<String, Vec<ScriptedAnswer>>,
    /// How long each call takes (at most 10 s), so that a page sees the
    /// refresh running between `refresh_started` and `refresh_finished`.
    #[serde(default)]
    pub call_delay_ms: u64,
}

/// One scripted answer of [`ScriptedUsageCollector`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ScriptedAnswer {
    /// The provider's reading: these windows, observed at the call.
    Ok { windows: Vec<ScriptedWindow> },
    /// A 429, with the `Retry-After` it carried.
    Throttled {
        #[serde(default)]
        retry_after_seconds: Option<u64>,
    },
    /// The provider says the account is signed out.
    SignedOut,
    /// The provider refused the credential.
    Invalid,
    /// A 403 from the usage endpoint.
    NoUsageScope,
    /// The answer changed shape.
    Drift,
    /// The call failed in transport.
    Error,
}

/// One window of a scripted reading.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ScriptedWindow {
    pub window_kind: WindowKind,
    #[serde(default)]
    pub scope: String,
    pub used_percent: f64,
    #[serde(default = "default_scripted_status")]
    pub status: WindowStatus,
    /// Seconds from the call to the window's reset.
    pub reset_in_seconds: i64,
}

fn default_scripted_status() -> WindowStatus {
    WindowStatus::Ok
}

/// The mock's stand-in for a provider usage API (module docs): answers each
/// scripted account from its queue, the last answer repeating, after the
/// scripted delay. It never makes a network call.
pub struct ScriptedUsageCollector {
    answers: Mutex<BTreeMap<String, Vec<ScriptedAnswer>>>,
    call_delay: Duration,
}

impl ScriptedUsageCollector {
    /// A collector answering from `script`.
    pub fn new(script: RefreshScriptSeed) -> Self {
        Self {
            answers: Mutex::new(script.answers),
            call_delay: Duration::from_millis(script.call_delay_ms.min(MAX_CALL_DELAY_MS)),
        }
    }

    /// The next answer for `account_id`: the head of its queue, or the last
    /// one once only it is left.
    fn next_answer(&self, account_id: &str) -> Option<ScriptedAnswer> {
        let mut answers = self.answers.lock().unwrap_or_else(|poison| poison.into_inner());
        let queue = answers.get_mut(account_id)?;
        if queue.len() > 1 {
            Some(queue.remove(0))
        } else {
            queue.first().cloned()
        }
    }
}

#[async_trait]
impl AccountLimitCollector for ScriptedUsageCollector {
    fn id(&self) -> CollectorId {
        CollectorId(SCRIPTED_COLLECTOR_ID)
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }

    fn supports(&self, account: &AccountRef) -> bool {
        self.answers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(&account.account_id)
            .is_some_and(|queue| !queue.is_empty())
    }

    fn host(&self, _account: &AccountRef) -> String {
        SCRIPTED_COLLECTOR_HOST.to_string()
    }

    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        if !self.call_delay.is_zero() {
            tokio::time::sleep(self.call_delay).await;
        }
        let answer = self.next_answer(&account.account_id).ok_or(CollectError::Unsupported)?;
        let windows = match answer {
            ScriptedAnswer::Ok { windows } => windows,
            ScriptedAnswer::Throttled {
                retry_after_seconds,
            } => {
                return Err(CollectError::Throttled {
                    retry_after: retry_after_seconds.map(Duration::from_secs),
                });
            }
            ScriptedAnswer::SignedOut => return Err(CollectError::SignedOut),
            ScriptedAnswer::Invalid => return Err(CollectError::INVALID),
            ScriptedAnswer::NoUsageScope => return Err(CollectError::NoUsageScope),
            ScriptedAnswer::Drift => {
                return Err(CollectError::unknown_variant(SCRIPTED_COLLECTOR_ID));
            }
            ScriptedAnswer::Error => return Err(CollectError::transport("connect")),
        };
        let observed = account.observed_account();
        let windows = windows
            .into_iter()
            .map(|window| WindowObservation {
                values: WindowValues {
                    account_id: observed.account_id.clone(),
                    agent: observed.agent.clone(),
                    limit_provider: observed.limit_provider,
                    window_kind: window.window_kind,
                    scope: window.scope,
                    label: None,
                    used_percent: Some(window.used_percent),
                    used: None,
                    limit_value: None,
                    unit: None,
                    status: window.status,
                    reset_at_ms: Some(
                        ctx.now_ms.saturating_add(window.reset_in_seconds.saturating_mul(1_000)),
                    ),
                    window_seconds: None,
                    observed_at_ms: ctx.now_ms,
                    source: LimitSource::ProviderApi,
                    source_detail: Some(SCRIPTED_COLLECTOR_ID.to_string()),
                    device_id: ctx.device_id.clone(),
                    observation_id: ObservationId::generate(ctx.now_ms),
                },
                observed_at_raw_ms: ctx.now_ms,
                reset_basis: ResetBasis::Absolute,
            })
            .collect();
        Ok(CollectedLimits {
            windows,
            facts: None,
            retry_after: None,
            variant: None,
            member_drifts: Vec::new(),
        })
    }
}

/// One credential registry account to seed: the agent's CLI name and the
/// account name. Nothing is stored for it, as for an account whose login
/// has not been captured yet.
#[derive(Debug, Deserialize)]
pub struct RegistryAccountSeed {
    pub agent: String,
    pub name: String,
}

/// What a seed stored.
#[derive(Debug, Serialize)]
pub struct AccountLimitsSeeded {
    pub windows: usize,
    pub credentials: usize,
    pub collectors: usize,
    pub registry: usize,
    /// Accounts the refresh script made refreshable.
    pub refresh_accounts: usize,
}

/// A login code for `GET /api/v1/auth/ui-login?code=`.
#[derive(Debug, Serialize)]
pub struct MockUiLoginCode {
    pub code: String,
}

fn bad_request(message: String) -> Response {
    (StatusCode::BAD_REQUEST, message).into_response()
}

fn internal(message: String) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, message).into_response()
}

/// Parse a seed object as `T`, giving it a fresh observation id when it has
/// none. `observed_at_field` names the time the id is stamped with.
fn with_observation_id<T: serde::de::DeserializeOwned>(
    mut value: serde_json::Value,
    observed_at_field: &str,
) -> Result<T, String> {
    let object = value.as_object_mut().ok_or("a seed entry must be an object")?;
    if !object.contains_key("observation_id") {
        let observed_at = object
            .get(observed_at_field)
            .and_then(serde_json::Value::as_i64)
            .ok_or_else(|| format!("a seed entry needs an integer `{observed_at_field}`"))?;
        object.insert(
            "observation_id".to_string(),
            serde_json::Value::String(ObservationId::generate(observed_at).to_string()),
        );
    }
    serde_json::from_value(value).map_err(|error| format!("malformed seed entry: {error}"))
}

fn default_org() -> String {
    TenantContext::default().org_id().as_str().to_string()
}

async fn seed_account_limits(
    State(state): State<AppState>,
    Json(seed): Json<AccountLimitsSeed>,
) -> Response {
    let org_id = default_org();
    let now_ms = chrono::Utc::now().timestamp_millis();
    // `for_database` announces each write, so a subscribed page sees it.
    let store = AccountLimitStore::for_database(&state.db);
    // The registry first, so that a page re-reading the list on the store's
    // notifications already finds the accounts.
    let registry = match seed_registry(&state, &seed.registry).await {
        Ok(added) => added,
        Err(response) => return response,
    };

    let mut observations = Vec::with_capacity(seed.windows.len());
    for value in seed.windows {
        let values: WindowValues = match with_observation_id(value, "observed_at_ms") {
            Ok(values) => values,
            Err(message) => return bad_request(message),
        };
        observations.push(WindowObservation {
            observed_at_raw_ms: values.observed_at_ms,
            values,
            reset_basis: ResetBasis::Absolute,
        });
    }
    let mut facts = Vec::with_capacity(seed.credentials.len());
    for value in seed.credentials {
        match with_observation_id::<CredentialFacts>(value, "observed_at_ms") {
            Ok(entry) => facts.push(entry),
            Err(message) => return bad_request(message),
        }
    }

    for observation in &observations {
        if let Err(error) = store.record_observation(&org_id, observation, None, now_ms).await {
            return internal(format!("record the observation: {error:#}"));
        }
    }
    for entry in &facts {
        if let Err(error) = store.upsert_credential_facts(&org_id, entry, now_ms).await {
            return internal(format!("store the credential facts: {error:#}"));
        }
    }
    let refresh_accounts = match seed.refresh {
        Some(script) => match install_refresh_script(&state, script).await {
            Ok(count) => count,
            Err(response) => return response,
        },
        None => 0,
    };
    let collectors = seed.collectors.len();
    for collector in seed.collectors {
        let row = CollectorStateRow {
            account_id: collector.account_id,
            collector: collector.collector,
            next_due_at_ms: collector.next_due_at_ms,
            last_attempt_at_ms: collector.last_attempt_at_ms,
            last_success_at_ms: collector.last_success_at_ms,
            consecutive_failures: collector.consecutive_failures,
            backoff_until_ms: collector.backoff_until_ms,
            last_outcome: collector.last_outcome,
            last_error_code: None,
            updated_at_ms: now_ms,
            refused_requests: Vec::new(),
            last_variant: None,
            exercise: Default::default(),
        };
        if let Err(error) = store.upsert_collector_state(&org_id, &row).await {
            return internal(format!("store the collector state: {error:#}"));
        }
    }

    Json(AccountLimitsSeeded {
        windows: observations.len(),
        credentials: facts.len(),
        collectors,
        registry,
        refresh_accounts,
    })
    .into_response()
}

/// Store an invented credential for every scripted account and install a
/// real refresh scheduler whose only collector follows `script` (module
/// docs). Returns how many accounts were scripted. A later script replaces
/// an earlier one.
async fn install_refresh_script(
    state: &AppState,
    script: RefreshScriptSeed,
) -> Result<usize, Response> {
    let Some(config) = state.config.credential_registry.as_ref() else {
        return Err(bad_request(
            "this mock server holds no credential registry".to_string(),
        ));
    };
    let registry = ah_credentials::storage::load_registry(config)
        .await
        .map_err(|error| internal(format!("load the registry: {error}")))?;
    let expires_at_ms = chrono::Utc::now().timestamp_millis() + 24 * 60 * 60 * 1_000;
    for account_id in script.answers.keys() {
        let account = registry
            .accounts
            .iter()
            .find(|account| {
                ah_account_limits::account_id(account.agent, &account.name) == *account_id
            })
            .ok_or_else(|| {
                bad_request(format!(
                    "`{account_id}` is not a registry account; seed it in `registry`"
                ))
            })?;
        if account.agent != ah_domain_types::AgentSoftware::Claude {
            return Err(bad_request(format!(
                "`{account_id}`: the mock scripts Claude accounts only"
            )));
        }
        // A Claude Code `/login` credential's shape, with invented values:
        // the scripted collector never presents it to anything.
        let credential = serde_json::json!({ "claudeAiOauth": {
            "accessToken": "mock-access-not-a-credential",
            "expiresAt": expires_at_ms,
            "scopes": ["user:inference", "user:profile"],
        }});
        ah_credentials::storage::write_account_credentials(
            config,
            account,
            &credential,
            None,
            None,
        )
        .await
        .map_err(|error| internal(format!("store the scripted credential: {error}")))?;
    }
    let scripted = script.answers.len();
    let database = state.db.clone();
    let org_id = default_org();
    let scheduler = AccountLimitsScheduler::new(SchedulerDeps {
        sessions: Arc::new(DatabaseSessionActivity::new(
            database.clone(),
            org_id.clone(),
        )),
        database,
        org_id,
        device_id: MOCK_DEVICE_ID.to_string(),
        // The defaults, as on a fresh daemon. The scheduler is only
        // installed for manual refreshes and never ticks, so neither the
        // adaptive schedule nor the staleness trigger (AL25, on by default)
        // runs here; a manual refresh runs regardless.
        settings: Arc::new(|| Ok(AccountLimitsSettings::default())),
        accounts: Arc::new(RegistryAccountSource::new(config.clone())),
        collectors: vec![Arc::new(ScriptedUsageCollector::new(script))],
        clock: Arc::new(SystemClock),
        jitter: Arc::new(RandomJitter),
    });
    state.config.account_limits_manual_refresh.install(Arc::new(scheduler));
    Ok(scripted)
}

/// Add `accounts` to the mock's credential registry with the real
/// `ah_credentials::storage`, as `ah credentials add` would; returns how many
/// were new. A mock without a registry refuses a non-empty list.
async fn seed_registry(
    state: &AppState,
    accounts: &[RegistryAccountSeed],
) -> Result<usize, Response> {
    if accounts.is_empty() {
        return Ok(0);
    }
    let Some(config) = state.config.credential_registry.as_ref() else {
        return Err(bad_request(
            "this mock server holds no credential registry".to_string(),
        ));
    };
    let mut registry = ah_credentials::storage::load_registry(config)
        .await
        .map_err(|error| internal(format!("load the registry: {error}")))?;
    let mut added = 0;
    for seed in accounts {
        let agent = seed
            .agent
            .parse::<ah_domain_types::AgentSoftware>()
            .map_err(|_| bad_request(format!("unknown agent `{}`", seed.agent)))?;
        let exists = registry
            .accounts
            .iter()
            .any(|account| account.agent == agent && account.name == seed.name);
        if !exists {
            registry.add_account(ah_credentials::Account::new(seed.name.clone(), agent));
            added += 1;
        }
    }
    ah_credentials::storage::save_registry(config, &registry)
        .await
        .map_err(|error| internal(format!("save the registry: {error}")))?;
    Ok(added)
}

async fn reset_account_limits(State(state): State<AppState>) -> Response {
    let org_id = default_org();
    for table in ACCOUNT_LIMIT_TABLES {
        // The table name is one of the constants above, never input.
        let sql = format!("DELETE FROM {table} WHERE org_id = ?");
        if let Err(error) = sqlx::query(&sql).bind(&org_id).execute(state.db.pool()).await {
            return internal(format!("clear {table}: {error}"));
        }
    }
    // And the registry with its stored credentials (the refresh script's),
    // so a spec starts with no account at all, and no refresh scheduler.
    state.config.account_limits_manual_refresh.uninstall();
    if let Some(config) = state.config.credential_registry.as_ref() {
        let empty = ah_credentials::types::AccountRegistry::new();
        if let Err(error) = ah_credentials::storage::save_registry(config, &empty).await {
            return internal(format!("clear the registry: {error}"));
        }
        if let Ok(keys) = config.keys_dir() {
            match tokio::fs::remove_dir_all(&keys).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return internal(format!("clear the stored credentials: {error}")),
            }
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn mint_ui_login_code(State(state): State<AppState>) -> Response {
    match state.ui_auth.mint(UiCredentialKind::LoginCode) {
        Ok(code) => Json(MockUiLoginCode { code }).into_response(),
        Err(error) => error.into_response(),
    }
}

// ---------------------------------------------------------------------------
// The hub a mock daemon relays (milestone AL41)
// ---------------------------------------------------------------------------

/// The hub file of [`file_hub_relay_setup`]: what a daemon's user
/// configuration and server catalog say about its hub (`sync-server`, the
/// `[servers.<name>]` entry and its key, `hub-timeout`), in one invented
/// fixture a test writes and removes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MockHubFile {
    /// The catalog name the view names.
    name: String,
    /// The hub's base URL (`http://127.0.0.1:<port>`).
    url: String,
    /// The daemon's API key on the hub.
    api_key: String,
    /// `credentials.account-limits.hub-timeout` in milliseconds; the
    /// default (3 s) when absent. 1 s to 60 s, as the setting.
    #[serde(default)]
    hub_timeout_ms: Option<u64>,
}

/// The hub file as last read, and what it resolved to.
type CachedResolution = Option<(String, ah_account_limits_hub::HubResolution)>;

/// The hub `path` names now: no file is no hub (`local_only`); a file that
/// does not parse, or whose URL gives no client, is a configured hub that
/// cannot be read (`local_fallback`, `refused`), as an unusable catalog entry
/// is. An unchanged file reuses its client, as the daemon's resolver does.
fn resolve_hub_file(
    path: &std::path::Path,
    cached: &Mutex<CachedResolution>,
) -> ah_account_limits_hub::HubResolution {
    use ah_account_limits_hub::{HubChoice, HubResolution, HubTarget, ReaderSettings};

    let not_configured = || HubResolution {
        choice: HubChoice::NotConfigured,
        settings: ReaderSettings::default(),
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return not_configured();
    };
    let mut cached = cached.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some((read, resolution)) = cached.as_ref() {
        if *read == text {
            return resolution.clone();
        }
    }
    let resolution = match serde_json::from_str::<MockHubFile>(&text) {
        Err(_) => HubResolution {
            choice: HubChoice::Unusable {
                name: "mock-hub".to_string(),
            },
            settings: ReaderSettings::default(),
        },
        Ok(file) => {
            let settings = ReaderSettings {
                hub_timeout: file
                    .hub_timeout_ms
                    .map(Duration::from_millis)
                    .filter(|timeout| {
                        (Duration::from_secs(1)..=Duration::from_secs(60)).contains(timeout)
                    })
                    .unwrap_or(ReaderSettings::default().hub_timeout),
                ..ReaderSettings::default()
            };
            let transport = ah_rest_client::RestClient::from_url(
                &file.url,
                ah_rest_client::AuthConfig::with_api_key(file.api_key.clone()),
            )
            .ok()
            .and_then(|client| ah_account_limits_hub::RestHubTransport::new(client).ok());
            let choice = match transport {
                Some(transport) => HubChoice::Hub(HubTarget {
                    identity: format!("{}\n{}", file.name, file.url),
                    name: file.name,
                    transport: Arc::new(transport),
                }),
                None => HubChoice::Unusable { name: file.name },
            };
            HubResolution { choice, settings }
        }
    };
    *cached = Some((text, resolution.clone()));
    resolution
}

/// A relay of the device daemon's account limits reads to the hub the JSON
/// file at `path` names (milestone AL41; [`MockHubFile`]), re-read on every
/// read as the daemon re-reads its configuration. The `mock_server` binary
/// installs it with `--account-limits-hub-config`, so the WebUI e2e can give
/// the mock daemon a real hub (a second `mock_server`, which relays nothing
/// and is therefore a hub) and take it away again: until the file exists the
/// daemon has no hub and answers `local_only`, as a daemon without a
/// `sync-server` does. The relay itself is the daemon's own
/// (`account_limits::relay`); only where its configuration comes from differs.
pub fn file_hub_relay_setup(
    path: std::path::PathBuf,
) -> crate::account_limits::relay::HubRelaySetup {
    let cached: Mutex<CachedResolution> = Mutex::new(None);
    crate::account_limits::relay::HubRelaySetup::new(
        Arc::new(move || resolve_hub_file(&path, &cached)),
        Arc::new(|| chrono::Utc::now().timestamp_millis()),
    )
}

/// The account limits mock-control routes; see the module documentation.
pub fn mock_account_limits_router() -> Router<AppState> {
    Router::new()
        .route(
            "/__mock__/account-limits",
            post(seed_account_limits).delete(reset_account_limits),
        )
        .route("/__mock__/ui-login-code", post(mint_ui_login_code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn a_seed_entry_without_an_id_gets_a_fresh_one_and_keeps_a_given_one() {
        let window = serde_json::json!({
            "account_id": "claude:work-a",
            "agent": "claude",
            "limit_provider": "anthropic",
            "window_kind": "rolling_5h",
            "scope": "",
            "label": null,
            "used_percent": 40.0,
            "used": null,
            "limit_value": null,
            "unit": null,
            "status": "ok",
            "reset_at_ms": 1_800_000_000_000_i64,
            "window_seconds": 18_000,
            "observed_at_ms": 1_799_999_000_000_i64,
            "source": "proxy_header",
            "source_detail": null,
            "device_id": "device-a",
        });
        let generated: WindowValues =
            with_observation_id(window.clone(), "observed_at_ms").expect("parses");
        assert!(ObservationId::parse(generated.observation_id.as_str()).is_ok());

        let given = ObservationId::generate(1_799_999_000_000).to_string();
        let mut with_id = window;
        with_id["observation_id"] = serde_json::Value::String(given.clone());
        let kept: WindowValues = with_observation_id(with_id, "observed_at_ms").expect("parses");
        assert_eq!(kept.observation_id.as_str(), given);
    }

    fn scripted_account(account_id: &str) -> AccountRef {
        let name = account_id.split_once(':').map_or(account_id, |(_, name)| name);
        AccountRef {
            account_id: account_id.to_string(),
            agent: ah_domain_types::AgentSoftware::Claude,
            account_name: name.to_string(),
            limit_provider: ah_account_limits::LimitProvider::Anthropic,
            credential_kind: None,
            headers: ah_account_limits::AccountHeaders::default(),
            access_expires_at_ms: None,
            oauth_scopes: None,
            google_cloud_project: None,
            browser_profile: None,
        }
    }

    /// The refresh script parses from the e2e helper's JSON, and the scripted
    /// collector answers each account in order, repeating its last answer,
    /// with provider-API windows stamped at the call; an unscripted account
    /// is neither supported nor answered.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_scripted_collector_answers_in_order_and_repeats_the_last() {
        let script: RefreshScriptSeed = serde_json::from_value(serde_json::json!({
            "answers": {
                "claude:work-a": [
                    { "outcome": "ok", "windows": [
                        { "window_kind": "rolling_5h", "used_percent": 12.5, "reset_in_seconds": 3600 },
                    ] },
                    { "outcome": "throttled", "retry_after_seconds": 300 },
                ],
                "claude:work-c": [],
            },
        }))
        .expect("the script parses");
        let collector = ScriptedUsageCollector::new(script);
        let ctx = CollectContext {
            device_id: "device-test".to_string(),
            now_ms: 1_800_000_000_000,
        };
        let work_a = scripted_account("claude:work-a");
        assert!(collector.supports(&work_a));
        assert!(!collector.supports(&scripted_account("claude:work-b")));
        assert!(
            !collector.supports(&scripted_account("claude:work-c")),
            "no answers"
        );

        let reading = collector.collect(&work_a, &ctx).await.expect("the first answer is ok");
        assert_eq!(reading.windows.len(), 1);
        let values = &reading.windows[0].values;
        assert_eq!(values.window_kind, WindowKind::Rolling5h);
        assert_eq!(values.used_percent, Some(12.5));
        assert_eq!(values.source, LimitSource::ProviderApi);
        assert_eq!(values.reset_at_ms, Some(1_800_000_000_000 + 3_600_000));
        assert_eq!(values.observed_at_ms, 1_800_000_000_000);
        assert_eq!(values.device_id, "device-test");
        assert_eq!(values.account_id, "claude:work-a");

        for _ in 0..2 {
            assert_eq!(
                collector.collect(&work_a, &ctx).await,
                Err(CollectError::Throttled {
                    retry_after: Some(Duration::from_secs(300))
                }),
                "the last answer repeats"
            );
        }
        assert_eq!(
            collector.collect(&scripted_account("claude:work-b"), &ctx).await,
            Err(CollectError::Unsupported)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_script_names_its_outcomes_and_caps_the_delay() {
        let script: RefreshScriptSeed = serde_json::from_value(serde_json::json!({
            "answers": { "claude:work-a": [
                { "outcome": "signed_out" }, { "outcome": "invalid" },
                { "outcome": "no_usage_scope" }, { "outcome": "drift" }, { "outcome": "error" },
                { "outcome": "throttled" },
            ] },
            "call_delay_ms": 3_600_000,
        }))
        .expect("the script parses");
        assert_eq!(
            script.answers["claude:work-a"],
            vec![
                ScriptedAnswer::SignedOut,
                ScriptedAnswer::Invalid,
                ScriptedAnswer::NoUsageScope,
                ScriptedAnswer::Drift,
                ScriptedAnswer::Error,
                ScriptedAnswer::Throttled {
                    retry_after_seconds: None
                },
            ]
        );
        let collector = ScriptedUsageCollector::new(script);
        assert_eq!(
            collector.call_delay,
            Duration::from_millis(MAX_CALL_DELAY_MS)
        );
        assert!(
            serde_json::from_value::<RefreshScriptSeed>(serde_json::json!({
                "answers": { "claude:work-a": [{ "outcome": "teleported" }] },
            }))
            .is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_malformed_seed_entry_is_refused_with_a_reason() {
        let error = with_observation_id::<WindowValues>(serde_json::json!({}), "observed_at_ms")
            .expect_err("no observed_at_ms");
        assert!(error.contains("observed_at_ms"), "{error}");
        let error = with_observation_id::<WindowValues>(
            serde_json::json!({ "observed_at_ms": 1, "window_kind": "fortnightly" }),
            "observed_at_ms",
        )
        .expect_err("unknown kind");
        assert!(error.starts_with("malformed seed entry"), "{error}");
        let error = with_observation_id::<WindowValues>(serde_json::json!([]), "observed_at_ms")
            .expect_err("not an object");
        assert!(error.contains("object"), "{error}");
    }

    /// AL41: the mock daemon's hub follows its file, as a daemon's follows
    /// its configuration. No hub is contacted: what is under test is what the
    /// file resolves to (the relay over a real hub is the WebUI e2e and
    /// `tests/account_limits_hub_relay.rs`).
    #[test]
    #[serial_test::parallel(env)]
    fn the_mock_hub_follows_its_file() {
        use ah_account_limits_hub::HubChoice;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hub.json");
        let cached = Mutex::new(None);
        // No file: no hub (`local_only`).
        assert!(matches!(
            resolve_hub_file(&path, &cached).choice,
            HubChoice::NotConfigured
        ));

        std::fs::write(
            &path,
            r#"{"name":"al41-hub","url":"http://127.0.0.1:9","api_key":"al41-invented-key","hub_timeout_ms":1500}"#,
        )
        .expect("write");
        let first = resolve_hub_file(&path, &cached);
        let HubChoice::Hub(target) = &first.choice else {
            panic!("a hub: {:?}", first.choice);
        };
        assert_eq!(target.name, "al41-hub");
        assert_eq!(first.settings.hub_timeout, Duration::from_millis(1500));
        // An unchanged file keeps its client.
        let HubChoice::Hub(again) = resolve_hub_file(&path, &cached).choice else {
            panic!("still a hub");
        };
        assert!(Arc::ptr_eq(&target.transport, &again.transport));

        // An out-of-range timeout is the default; a file that does not
        // parse is a configured hub that cannot be read.
        std::fs::write(
            &path,
            r#"{"name":"al41-hub","url":"http://127.0.0.1:9","api_key":"k","hub_timeout_ms":5}"#,
        )
        .expect("write");
        assert_eq!(
            resolve_hub_file(&path, &cached).settings.hub_timeout,
            Duration::from_secs(3)
        );
        std::fs::write(&path, r#"{"name":"al41-hub","url":"#).expect("write");
        assert!(matches!(
            resolve_hub_file(&path, &cached).choice,
            HubChoice::Unusable { .. }
        ));
        // Removed again: no hub.
        std::fs::remove_file(&path).expect("remove");
        assert!(matches!(
            resolve_hub_file(&path, &cached).choice,
            HubChoice::NotConfigured
        ));
    }
}
