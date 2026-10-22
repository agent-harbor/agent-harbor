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
//! * `DELETE /__mock__/account-limits` removes every account limits row of
//!   the default organization and empties the registry, so a spec starts from nothing.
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

use ah_account_limits::{
    CollectorOutcome, CredentialFacts, ObservationId, ResetBasis, WindowObservation, WindowValues,
};
use ah_local_db::{AccountLimitStore, CollectorStateRow, TenantContext};
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, Serialize};

use crate::data_auth::UiCredentialKind;
use crate::state::AppState;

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
    })
    .into_response()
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
    // And the registry, so a spec starts with no account at all.
    if let Some(config) = state.config.credential_registry.as_ref() {
        let empty = ah_credentials::types::AccountRegistry::new();
        if let Err(error) = ah_credentials::storage::save_registry(config, &empty).await {
            return internal(format!("clear the registry: {error}"));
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

    #[test]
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
}
