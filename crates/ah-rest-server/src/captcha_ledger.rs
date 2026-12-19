// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The captcha spend ledger's server half (`specs/Browser-Automation/Browser-Command.md`
//! § "Solving a captcha", steps 3 to 5; milestone AQ12).
//!
//! The daemon's browser helper (`ah browser internal-run`) asks this server,
//! the one that holds the session's grant, for a solve: the provider, its
//! suspension, the session's captcha capability and the monthly caps are
//! decided here in one call ([`reserve_solve`]), and the cost the provider
//! reports is settled here once ([`settle_solve`]). Everything that bounds the
//! spend is read here, never from the helper or the session:
//!
//! - the provider and its caps come from this server's configuration
//!   layers: the organization's layer in the database (`Scope::DbOrg`,
//!   whose `monthly-cap-minor` is the organization's cap and
//!   `monthly-cap-per-user-minor` each member's) and its own file layers
//!   (the user's `monthly-cap-minor` is that user's own cap;
//!   `ah_config_types::captcha_solver::resolve_captcha_caps`);
//! - the requesting user is the session's owner as the database records it;
//! - the reservation is one transaction on the ledger in this server's
//!   database ([`ah_local_db::CaptchaLedgerStore`]), which every daemon of the
//!   organization spends through.
//!
//! **The helper's credential.** The daemon registered the helper with a
//! random id and key bound to the organization and the session it serves
//! ([`crate::handoff_hosts::HandoffHosts::register_helper`]). Each call
//! carries the id ([`HELPER_ID_HEADER`]) and the key's HMAC over
//! [`request_message`] ([`HELPER_MAC_HEADER`]), so the call names no
//! organization, session or user of its own, and a session, which never
//! holds the key, cannot make one.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method};
use chrono::{Datelike as _, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{info, warn};

use ah_config_types::captcha_solver::{
    CaptchaCaps, CaptchaSolverConfig, resolve_captcha_solver, resolve_ledger_server,
};
use ah_local_db::{
    CaptchaLedgerStore, CaptchaReservationRequest, CaptchaReserveOutcome, CaptchaSettleOutcome,
    TenantContext,
};
use ah_rest_api_contract::org::RequestCategory;

use crate::error::{ServerError, ServerResult};
use crate::handlers::approvals::{caller_holds, require_person, resolve_caller};
use crate::handlers::session_capabilities::{
    CaptchaCover, audit_captcha_use, reserve_captcha_cover,
};
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;

/// The route a helper reserves a solve on.
pub const RESERVATIONS_PATH: &str = "/api/v1/browser-helpers/captcha-reservations";
/// The route a helper settles a reservation on.
pub const SETTLEMENTS_PATH: &str = "/api/v1/browser-helpers/captcha-settlements";
/// The header naming the helper's registration id.
pub const HELPER_ID_HEADER: &str = "x-ah-helper-id";
/// The header carrying the helper key's HMAC over [`request_message`].
pub const HELPER_MAC_HEADER: &str = "x-ah-helper-mac";
/// The variable naming the daemon's URL to a helper, for these routes.
pub const LEDGER_URL_ENV: &str = "AH_CAPTCHA_LEDGER_URL";
/// The user a session no user created is counted under (a single-owner
/// daemon's own sessions).
pub const UNATTRIBUTED_USER: &str = "local-owner";

/// What a helper's key signs for one call: the route and the SHA-256 of the
/// body, under a prefix no handoff attestation (a view URL) can carry.
#[must_use]
pub fn request_message(path: &str, body: &[u8]) -> String {
    use sha2::Digest as _;
    format!(
        "captcha-ledger\n{path}\n{}",
        hex::encode(sha2::Sha256::digest(body))
    )
}

/// The calendar month (UTC) of `now`, as the ledger keys it.
#[must_use]
pub fn ledger_month(now: chrono::DateTime<Utc>) -> String {
    format!("{:04}-{:02}", now.year(), now.month())
}

/// The body of a reservation.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReservationBody {
    /// The page's host.
    pub site: String,
    /// The attempt's id (`captcha-<uuid>`), for the audit and the grant.
    pub attempt_id: String,
}

/// The provider a reservation was made for, as this server configures it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReservedProvider {
    pub provider: String,
    pub adapter: String,
    pub url: String,
    /// The vault credential's name (`vault:<name>`), never a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    pub currency: String,
    pub max_cost_per_solve_minor: u64,
    pub timeout_secs: u64,
}

/// The answer to a reservation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ReservationAnswer {
    /// Reserved: call the provider once, then settle `reservation_id`.
    #[serde(rename_all = "camelCase")]
    Reserved {
        reservation_id: String,
        grant_id: String,
        provider: ReservedProvider,
        caps: CaptchaCaps,
    },
    /// Not reserved; the person solves it. `reason` is the script's
    /// (`no_provider`, `provider_unavailable`, `provider_suspended`,
    /// `no_capability`, `cancel_window`, `cap_reached`).
    #[serde(rename_all = "camelCase")]
    Refused {
        reason: String,
        message: String,
        /// `cap_reached`: the cap it would pass (`organization` or `user`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cap: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spent_minor: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cap_minor: Option<u64>,
    },
}

impl ReservationAnswer {
    fn refused(reason: &str, message: impl Into<String>) -> Self {
        Self::Refused {
            reason: reason.to_string(),
            message: message.into(),
            cap: None,
            spent_minor: None,
            cap_minor: None,
        }
    }
}

/// The body of a settlement.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettlementBody {
    pub reservation_id: String,
    /// What the provider reported; absent: no report (the reservation stays
    /// counted).
    #[serde(default)]
    pub cost_minor: Option<u64>,
    /// The attempt, for the audit.
    pub attempt_id: String,
}

/// The answer to a settlement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettlementAnswer {
    /// `settled`, `already_settled` or `unknown`.
    pub outcome: String,
    /// The cost passed `max-cost-per-solve-minor`: the provider is suspended
    /// for the organization for the month.
    pub overcharged: bool,
}

/// The provider this server's layers configure for `org_id`, with its caps.
///
/// # Errors
///
/// The configuration is invalid (no cap, a reservation above the smallest
/// cap, an unreadable layer): the caller refuses `provider_unavailable`.
pub async fn resolve_provider(
    state: &AppState,
    org_id: &str,
) -> Result<Option<CaptchaSolverConfig>, String> {
    let (config, ignored) = resolve_provider_reporting(state, org_id).await?;
    for ignored in &ignored {
        warn!(target: "ah_audit", event = "captcha_solver_config_ignored", org = %org_id, "{ignored}");
    }
    Ok(config)
}

/// [`resolve_provider`], with one message per key it ignored (a cap in a
/// layer that does not own it) instead of auditing them.
///
/// # Errors
///
/// As [`resolve_provider`].
pub async fn resolve_provider_reporting(
    state: &AppState,
    org_id: &str,
) -> Result<(Option<CaptchaSolverConfig>, Vec<String>), String> {
    let documents = layer_documents(state, org_id, true).await?;
    let resolved = resolve_captcha_solver(
        documents.iter().map(|(scope, document)| (scope.policy_scope_ref(), document)),
    )?;
    Ok((resolved.config, resolved.ignored))
}

/// This server's configuration layers for `org_id`, lowest precedence
/// first: its system file, the organization's database layer and, with
/// `with_user`, its user's file.
async fn layer_documents(
    state: &AppState,
    org_id: &str,
    with_user: bool,
) -> Result<Vec<(config_core::Scope, Value)>, String> {
    use config_core::Scope;
    let mut paths = config_core::paths::discover_paths(None);
    if let Some(user) = &state.config.user_config_path {
        paths.user = user.clone();
    }
    let mut documents: Vec<(Scope, Value)> = Vec::new();
    if paths.system.exists() {
        let layer = config_core::loader::read_layer(&paths.system, Scope::System)
            .map_err(|error| format!("the system configuration: {error:?}"))?;
        documents.push((Scope::System, layer.json));
    }
    let selectors = crate::config::DbLayerSelectors {
        org_id,
        team_key: None,
        workspace_key: None,
        repo_key: None,
    };
    let injected = crate::config::assemble_db_injected_layers(&state.db, &selectors)
        .await
        .map_err(|error| format!("the organization's configuration: {error}"))?;
    for layer in injected {
        if layer.scope == Scope::DbOrg {
            documents.push((Scope::DbOrg, layer.json));
        }
    }
    if with_user && paths.user.exists() {
        let layer = config_core::loader::read_layer(&paths.user, Scope::User)
            .map_err(|error| format!("the user's configuration: {error:?}"))?;
        documents.push((Scope::User, layer.json));
    }
    Ok(documents)
}

/// The server whose ledger this daemon reserves on for `org_id`
/// (`captcha-solver.ledger-server`; AQ13), with one message per value
/// ignored (a user's value the organization's layer overrides, a value in a
/// layer that may not set it).
///
/// # Errors
///
/// A layer cannot be read, or names something that is not a catalog name.
pub async fn resolve_ledger_server_reporting(
    state: &AppState,
    org_id: &str,
) -> Result<(Option<String>, Vec<String>), String> {
    let documents = layer_documents(state, org_id, true).await?;
    resolve_ledger_server(
        documents.iter().map(|(scope, document)| (scope.policy_scope_ref(), document)),
    )
}

/// The provider this server's organization layer configures, for a
/// reservation a daemon forwarded (AQ13): its system file and its
/// organization's database layer, never this server's own user file (that
/// is its own operator's, not the requesting user's), with
/// `user_own_minor` as the requesting user's own cap.
///
/// # Errors
///
/// As [`resolve_provider`].
pub async fn resolve_provider_for_daemon(
    state: &AppState,
    org_id: &str,
    user_own_minor: Option<u64>,
) -> Result<Option<CaptchaSolverConfig>, String> {
    let documents = layer_documents(state, org_id, false).await?;
    let mut documents: Vec<(config_core::Scope, Value)> = documents;
    // The user's own cap, as the daemon read it from its user's layer: a
    // layer of its own, so it is checked like any user's cap and can only
    // lower that user's cap.
    if let Some(cap) = user_own_minor {
        documents.push((
            config_core::Scope::User,
            json!({ ah_config_types::captcha_solver::CAPTCHA_SOLVER_KEY: { "monthly-cap-minor": cap } }),
        ));
    }
    let resolved = resolve_captcha_solver(
        documents.iter().map(|(scope, document)| (scope.policy_scope_ref(), document)),
    )?;
    for ignored in &resolved.ignored {
        warn!(target: "ah_audit", event = "captcha_solver_config_ignored", org = %org_id, "{ignored}");
    }
    Ok(resolved.config)
}

/// The user's own monthly cap, from this daemon's user layer.
async fn user_own_cap(state: &AppState, org_id: &str) -> Result<Option<u64>, String> {
    let documents = layer_documents(state, org_id, true).await?;
    let (caps, _) = ah_config_types::captcha_solver::resolve_captcha_caps(
        documents
            .iter()
            .filter(|(scope, _)| *scope == config_core::Scope::User)
            .map(|(scope, document)| (scope.policy_scope_ref(), document)),
    )?;
    Ok(caps.user_own_minor)
}

/// The session's owner as the database records it ([`UNATTRIBUTED_USER`]
/// when no user created it).
async fn session_user(state: &AppState, session_id: &str) -> ServerResult<String> {
    let mut conn = state
        .db
        .pool()
        .acquire()
        .await
        .map_err(|e| ServerError::Internal(e.to_string()))?;
    let owner = ah_local_db::BadgeLedgerStore::session_owner_on(&mut conn, session_id)
        .await
        .map_err(|e| ServerError::Internal(e.to_string()))?;
    Ok(owner
        .and_then(|owner| owner.created_by_user_id)
        .unwrap_or_else(|| UNATTRIBUTED_USER.to_string()))
}

/// Decide a solve for `session_id` of `org_id` on `site` and reserve it
/// (module docs): steps 3 to 5 of Browser-Command.md § "Solving a captcha",
/// in that order.
pub async fn reserve_solve(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    site: &str,
    attempt_id: &str,
) -> ServerResult<ReservationAnswer> {
    let tenant = TenantContext::new(
        ah_local_db::TenantId::new(org_id).map_err(|e| ServerError::BadRequest(e.to_string()))?,
    );
    // The organization's ledger on another server (AQ13): the grant is
    // checked here, the provider, the caps and the reservation there.
    let (ledger_server, ignored) = match resolve_ledger_server_reporting(state, org_id).await {
        Ok(found) => found,
        Err(why) => {
            return Ok(ReservationAnswer::refused(
                "provider_unavailable",
                format!("the captcha solver is unavailable: {why}"),
            ));
        }
    };
    for ignored in &ignored {
        warn!(target: "ah_audit", event = "captcha_solver_config_ignored", org = %org_id, "{ignored}");
    }
    if let Some(server) = ledger_server {
        return forward_reservation(
            state, &tenant, org_id, &server, session_id, site, attempt_id,
        )
        .await;
    }
    // 3. The provider, as this server configures it, and its suspension.
    let config = match resolve_provider(state, org_id).await {
        Ok(Some(config)) => config,
        Ok(None) => {
            return Ok(ReservationAnswer::refused(
                "no_provider",
                "no captcha solver is configured",
            ));
        }
        Err(why) => {
            return Ok(ReservationAnswer::refused(
                "provider_unavailable",
                format!("the captcha solver is unavailable: {why}"),
            ));
        }
    };
    let now = Utc::now();
    let month = ledger_month(now);
    let ledger = CaptchaLedgerStore::new(state.db.pool());
    if let Some(suspension) = ledger
        .suspension(org_id, &config.provider, &month)
        .await
        .map_err(|e| ServerError::Internal(e.to_string()))?
        .filter(|suspension| suspension.reenabled_at_ms.is_none())
    {
        return Ok(ReservationAnswer::refused(
            "provider_suspended",
            format!(
                "the solver {} is suspended for the organization this month: it charged {} {} \
                 minor units for a solve reserved at {}; an administrator re-enables it",
                config.provider, suspension.cost_minor, config.currency, suspension.max_cost_minor
            ),
        ));
    }
    // 4. The session's own grant (the use is recorded on it).
    let grant_id = match grant_cover(state, &tenant, session_id, site, attempt_id).await? {
        Ok(grant_id) => grant_id,
        Err(refused) => return Ok(refused),
    };
    // 5. The caps: checked and reserved in one transaction.
    let user_id = session_user(state, session_id).await?;
    reserve_in_ledger(
        state,
        &tenant,
        org_id,
        &user_id,
        session_id,
        attempt_id,
        &config,
        Some(&grant_id),
    )
    .await
}

/// The session's grant that covers a solve on `site` (step 4; the use is
/// recorded on it), or the refusal to answer.
async fn grant_cover(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
    site: &str,
    attempt_id: &str,
) -> ServerResult<Result<String, ReservationAnswer>> {
    let registry = state.capability_registry.current();
    let cover = reserve_captcha_cover(
        &state.db,
        tenant,
        registry.as_ref(),
        session_id,
        site,
        attempt_id,
    )
    .await?;
    Ok(match cover {
        CaptchaCover::Covered { grant_id } => Ok(grant_id),
        CaptchaCover::CoveredByPolicy { policy_id, .. } => Ok(policy_id),
        CaptchaCover::Denied { reason } => Err(ReservationAnswer::refused("no_capability", reason)),
        CaptchaCover::NotGranted => Err(ReservationAnswer::refused(
            "no_capability",
            format!("the session holds no captcha capability for {site}"),
        )),
        CaptchaCover::HasCancelWindow {
            grant_id,
            window_seconds,
        } => Err(ReservationAnswer::refused(
            "cancel_window",
            format!(
                "the capability that covers the session's captcha ({grant_id}) has a cancel \
                 window of {window_seconds} s, which a captcha cannot wait for"
            ),
        )),
    })
}

/// Step 5 on this server's ledger: reserve `config`'s
/// `max-cost-per-solve-minor` for `user_id` of `org_id` under every cap
/// `config` carries, in one transaction. `grant_id`: the grant this server
/// holds for the session (a cap refusal is recorded on it); `None` for a
/// reservation a daemon forwarded, whose grant is that daemon's.
#[allow(clippy::too_many_arguments)]
async fn reserve_in_ledger(
    state: &AppState,
    tenant: &TenantContext,
    org_id: &str,
    user_id: &str,
    session_id: &str,
    attempt_id: &str,
    config: &CaptchaSolverConfig,
    grant_id: Option<&str>,
) -> ServerResult<ReservationAnswer> {
    let now = Utc::now();
    let month = ledger_month(now);
    let ledger = CaptchaLedgerStore::new(state.db.pool());
    let outcome = ledger
        .reserve(&CaptchaReservationRequest {
            org_id,
            user_id,
            provider: &config.provider,
            currency: &config.currency,
            month: &month,
            organization_cap_minor: config.caps.organization_minor,
            user_cap_minor: config.caps.user_minor(),
            amount_minor: config.max_cost_per_solve_minor,
            session_id,
            attempt_id,
            now_ms: now.timestamp_millis(),
        })
        .await
        .map_err(|e| ServerError::Internal(e.to_string()))?;
    match outcome {
        CaptchaReserveOutcome::Reserved { reservation_id } => {
            info!(
                target: "ah_audit",
                event = "captcha_spend_reserved",
                attempt_id = %attempt_id,
                session_id = %session_id,
                org = %org_id,
                user = %user_id,
                provider = %config.provider,
                reservation_id = %reservation_id,
                reserved_minor = config.max_cost_per_solve_minor,
                "a captcha solve was reserved against the monthly caps"
            );
            Ok(ReservationAnswer::Reserved {
                reservation_id,
                grant_id: grant_id.unwrap_or_default().to_string(),
                provider: ReservedProvider {
                    provider: config.provider.clone(),
                    adapter: "http".to_string(),
                    url: config.url.clone(),
                    credential: config.credential.as_ref().map(|c| c.name.clone()),
                    currency: config.currency.clone(),
                    max_cost_per_solve_minor: config.max_cost_per_solve_minor,
                    timeout_secs: config.timeout_secs,
                },
                caps: config.caps,
            })
        }
        CaptchaReserveOutcome::CapReached {
            cap,
            spent_minor,
            cap_minor,
        } => {
            warn!(
                target: "ah_audit",
                event = "captcha_spend_cap_reached",
                attempt_id = %attempt_id,
                session_id = %session_id,
                org = %org_id,
                user = %user_id,
                provider = %config.provider,
                cap = cap.as_str(),
                spent_minor,
                cap_minor,
                reserve_minor = config.max_cost_per_solve_minor,
                currency = %config.currency,
                "a captcha solve would pass a monthly cap"
            );
            if let Some(grant_id) = grant_id {
                audit_captcha_use(
                    &state.db,
                    tenant,
                    grant_id,
                    attempt_id,
                    &format!("refused: the {} monthly cap is spent", cap.as_str()),
                )
                .await;
            }
            Ok(ReservationAnswer::Refused {
                reason: "cap_reached".to_string(),
                message: format!(
                    "the {} monthly cap is spent ({spent_minor} of {cap_minor} {} minor units)",
                    cap.as_str(),
                    config.currency
                ),
                cap: Some(cap.as_str().to_string()),
                spent_minor: Some(spent_minor),
                cap_minor: Some(cap_minor),
            })
        }
        CaptchaReserveOutcome::Suspended { .. } => Ok(ReservationAnswer::refused(
            "provider_suspended",
            format!(
                "the solver {} is suspended for the organization this month; an administrator \
                 re-enables it",
                config.provider
            ),
        )),
    }
}

/// Settle reservation `reservation_id` of `org_id` with the cost the
/// provider reported, once (module docs).
pub async fn settle_solve(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    body: &SettlementBody,
) -> ServerResult<SettlementAnswer> {
    // A reservation made on the organization's ledger server is settled
    // there (AQ13).
    if let Ok((Some(server), _)) = resolve_ledger_server_reporting(state, org_id).await {
        let mut forwarded = json!({
            "sessionId": session_id,
            "reservationId": body.reservation_id,
            "attemptId": body.attempt_id,
        });
        if let Some(cost) = body.cost_minor {
            forwarded["costMinor"] = json!(cost);
        }
        let answer =
            forward(state, &server, HUB_SETTLEMENTS_PATH, &forwarded).await.map_err(|why| {
                ServerError::ServiceUnavailable(format!(
                    "the captcha ledger server {server} could not settle the solve: {why}"
                ))
            })?;
        return serde_json::from_value(answer).map_err(|error| {
            ServerError::ServiceUnavailable(format!(
                "the captcha ledger server {server} answered something unreadable: {error}"
            ))
        });
    }
    settle_in_ledger(state, org_id, session_id, body).await
}

/// Settle on this server's ledger (module docs).
async fn settle_in_ledger(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    body: &SettlementBody,
) -> ServerResult<SettlementAnswer> {
    let ledger = CaptchaLedgerStore::new(state.db.pool());
    let outcome = ledger
        .settle(
            org_id,
            &body.reservation_id,
            body.cost_minor,
            Utc::now().timestamp_millis(),
        )
        .await
        .map_err(|e| ServerError::Internal(e.to_string()))?;
    Ok(match outcome {
        CaptchaSettleOutcome::Settled { overcharged } => {
            if overcharged {
                warn!(
                    target: "ah_audit",
                    event = "captcha_overcharged",
                    attempt_id = %body.attempt_id,
                    session_id = %session_id,
                    org = %org_id,
                    reservation_id = %body.reservation_id,
                    cost_minor = ?body.cost_minor,
                    "a captcha solver charged more than max-cost-per-solve-minor; it is suspended \
                     for the organization until an administrator re-enables it"
                );
            }
            SettlementAnswer {
                outcome: "settled".to_string(),
                overcharged,
            }
        }
        CaptchaSettleOutcome::AlreadySettled => SettlementAnswer {
            outcome: "already_settled".to_string(),
            overcharged: false,
        },
        CaptchaSettleOutcome::Unknown => SettlementAnswer {
            outcome: "unknown".to_string(),
            overcharged: false,
        },
    })
}

/// The route a daemon forwards a reservation to on its organization's
/// ledger server (AQ13).
pub const HUB_RESERVATIONS_PATH: &str = "/api/v1/captcha-ledger/reservations";
/// The route a daemon forwards a settlement to on that server.
pub const HUB_SETTLEMENTS_PATH: &str = "/api/v1/captcha-ledger/settlements";

/// POST `body` to `path` of catalog server `server`, through this daemon's
/// connection to it; any failure is the reason, credential-free.
async fn forward(
    state: &AppState,
    server: &str,
    path: &str,
    body: &Value,
) -> Result<Value, String> {
    let Some(upstream) = state.config.fleet_upstream.get() else {
        return Err("this daemon has no connection to its servers".to_string());
    };
    upstream
        .captcha_ledger_post(server, path, body)
        .await
        .map_err(|error| match error {
            crate::fleet_upstream::FleetUpstreamError::UnknownServer(name) => {
                format!("no [servers.{name}] entry")
            }
            crate::fleet_upstream::FleetUpstreamError::Unavailable { detail, .. } => {
                format!("it is not reachable ({detail})")
            }
            crate::fleet_upstream::FleetUpstreamError::Refused {
                status, problem, ..
            } => format!(
                "it answered {status}: {}",
                if problem.detail.is_empty() {
                    &problem.title
                } else {
                    &problem.detail
                }
            ),
        })
}

/// Answer a helper's reservation through the organization's ledger on
/// `server` (Browser-Command.md § "Solving a captcha", "The organization's
/// server ledger"): the session's grant is checked here; the rest is that
/// server's. Nothing is ever reserved in this daemon's own tables: a server
/// that cannot be reached, or an answer that cannot be read, refuses
/// `cap_unavailable`.
async fn forward_reservation(
    state: &AppState,
    tenant: &TenantContext,
    org_id: &str,
    server: &str,
    session_id: &str,
    site: &str,
    attempt_id: &str,
) -> ServerResult<ReservationAnswer> {
    let grant_id = match grant_cover(state, tenant, session_id, site, attempt_id).await? {
        Ok(grant_id) => grant_id,
        Err(refused) => return Ok(refused),
    };
    let unavailable = |why: String| {
        warn!(
            target: "ah_audit",
            event = "captcha_solve_refused",
            attempt_id = %attempt_id,
            session_id = %session_id,
            org = %org_id,
            ledger_server = %server,
            reason = "cap_unavailable",
            detail = %why,
            "the organization's captcha ledger server could not be reached; nothing is reserved"
        );
        Ok(ReservationAnswer::refused(
            "cap_unavailable",
            format!("the captcha ledger server {server} is unavailable: {why}"),
        ))
    };
    let user_own = match user_own_cap(state, org_id).await {
        Ok(cap) => cap,
        Err(why) => return unavailable(format!("the user's cap: {why}")),
    };
    let mut body = json!({ "sessionId": session_id, "site": site, "attemptId": attempt_id });
    if let Some(cap) = user_own {
        body["userOwnCapMinor"] = json!(cap);
    }
    let answer = match forward(state, server, HUB_RESERVATIONS_PATH, &body).await {
        Ok(answer) => answer,
        Err(why) => return unavailable(why),
    };
    match serde_json::from_value::<ReservationAnswer>(answer) {
        // The grant that covers it is this daemon's.
        Ok(ReservationAnswer::Reserved {
            reservation_id,
            provider,
            caps,
            ..
        }) => Ok(ReservationAnswer::Reserved {
            reservation_id,
            grant_id,
            provider,
            caps,
        }),
        Ok(refused @ ReservationAnswer::Refused { .. }) => Ok(refused),
        Err(error) => unavailable(format!("its answer could not be read: {error}")),
    }
}

/// A forwarded reservation's body (AQ13).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HubReservationBody {
    /// The daemon's session, which this server mirrors from that daemon.
    pub session_id: String,
    pub site: String,
    pub attempt_id: String,
    /// The user's own cap, from the daemon's user layer: it can only lower
    /// the user's cap.
    #[serde(default)]
    pub user_own_cap_minor: Option<u64>,
}

/// A forwarded settlement's body (AQ13).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HubSettlementBody {
    pub session_id: String,
    pub reservation_id: String,
    #[serde(default)]
    pub cost_minor: Option<u64>,
    pub attempt_id: String,
}

/// The user a forwarded call counts under: the user the session's mirror
/// records, when it was registered from the calling device (module docs).
async fn mirrored_session_user(
    state: &AppState,
    tenant: &TenantContext,
    principal: &AuthenticatedTenantPrincipal,
    headers: &HeaderMap,
    session_id: &str,
) -> ServerResult<String> {
    let device = headers
        .get(ah_rest_api_contract::direct_sessions::DIRECT_SESSION_ORIGIN_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|device| !device.is_empty())
        .ok_or_else(|| {
            ServerError::Forbidden(
                "a forwarded captcha reservation names the device it comes from".to_string(),
            )
        })?;
    let mirror =
        crate::handlers::direct_sessions::direct_session(state, tenant, session_id).await?;
    let Some(mirror) = mirror.filter(|mirror| mirror.origin_device_id == device) else {
        warn!(
            target: "ah_audit",
            event = "captcha_forwarded_reservation_refused",
            org = %tenant.org_id().as_str(),
            "a forwarded captcha ledger call named a session this server does not mirror from \
             that device"
        );
        return Err(ServerError::Forbidden(
            "this server does not hold that session's mirror from the calling device".to_string(),
        ));
    };
    Ok(mirror
        .launcher_user_id
        .or_else(|| principal.user_id.clone())
        .unwrap_or_else(|| UNATTRIBUTED_USER.to_string()))
}

/// `POST /api/v1/captcha-ledger/reservations`: a daemon of the organization
/// forwards its helper's reservation to this server's ledger (AQ13).
pub async fn post_hub_reservation(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<HubReservationBody>,
) -> ServerResult<Json<ReservationAnswer>> {
    let user_id =
        mirrored_session_user(&state, &tenant, &principal, &headers, &body.session_id).await?;
    let org_id = tenant.org_id().as_str().to_string();
    let config = match resolve_provider_for_daemon(&state, &org_id, body.user_own_cap_minor).await {
        Ok(Some(config)) => config,
        Ok(None) => {
            return Ok(Json(ReservationAnswer::refused(
                "no_provider",
                "the organization's ledger server configures no captcha solver",
            )));
        }
        Err(why) => {
            return Ok(Json(ReservationAnswer::refused(
                "provider_unavailable",
                format!("the captcha solver is unavailable: {why}"),
            )));
        }
    };
    if let Some(refused) = suspension_refusal(&state, &org_id, &config).await? {
        return Ok(Json(refused));
    }
    Ok(Json(
        reserve_in_ledger(
            &state,
            &tenant,
            &org_id,
            &user_id,
            &body.session_id,
            &body.attempt_id,
            &config,
            None,
        )
        .await?,
    ))
}

/// `POST /api/v1/captcha-ledger/settlements`: the daemon settles a
/// reservation it forwarded, once (AQ13). Only a reservation this server
/// made for that device's mirrored session is settled.
pub async fn post_hub_settlement(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<HubSettlementBody>,
) -> ServerResult<Json<SettlementAnswer>> {
    mirrored_session_user(&state, &tenant, &principal, &headers, &body.session_id).await?;
    let org_id = tenant.org_id().as_str().to_string();
    let reserved_for = CaptchaLedgerStore::new(state.db.pool())
        .reservation_session(&org_id, &body.reservation_id)
        .await
        .map_err(|e| ServerError::Internal(e.to_string()))?;
    if reserved_for.as_deref() != Some(body.session_id.as_str()) {
        return Err(ServerError::NotFound(
            "no such reservation for that session".to_string(),
        ));
    }
    Ok(Json(
        settle_in_ledger(
            &state,
            &org_id,
            &body.session_id,
            &SettlementBody {
                reservation_id: body.reservation_id,
                cost_minor: body.cost_minor,
                attempt_id: body.attempt_id,
            },
        )
        .await?,
    ))
}

/// The provider's suspension this month, as a refusal.
async fn suspension_refusal(
    state: &AppState,
    org_id: &str,
    config: &CaptchaSolverConfig,
) -> ServerResult<Option<ReservationAnswer>> {
    let month = ledger_month(Utc::now());
    Ok(CaptchaLedgerStore::new(state.db.pool())
        .suspension(org_id, &config.provider, &month)
        .await
        .map_err(|e| ServerError::Internal(e.to_string()))?
        .filter(|suspension| suspension.reenabled_at_ms.is_none())
        .map(|suspension| {
            ReservationAnswer::refused(
                "provider_suspended",
                format!(
                    "the solver {} is suspended for the organization this month: it charged {} {} \
                     minor units for a solve reserved at {}; an administrator re-enables it",
                    config.provider,
                    suspension.cost_minor,
                    config.currency,
                    suspension.max_cost_minor
                ),
            )
        }))
}

/// The helper a call comes from, by its registration (module docs).
fn attested_helper(
    state: &AppState,
    headers: &HeaderMap,
    path: &str,
    body: &[u8],
) -> ServerResult<(String, String)> {
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let (Some(id), Some(mac)) = (header(HELPER_ID_HEADER), header(HELPER_MAC_HEADER)) else {
        return Err(ServerError::Auth(
            "a captcha ledger call comes from a browser helper the daemon started".to_string(),
        ));
    };
    state
        .handoff_hosts
        .helper_attesting(id, &request_message(path, body), mac)
        .ok_or_else(|| {
            ServerError::Auth("the call is not attested by a running browser helper".to_string())
        })
}

/// `POST /api/v1/browser-helpers/captcha-reservations` (module docs).
pub async fn post_reservation(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> ServerResult<Json<ReservationAnswer>> {
    let (org, session) = attested_helper(&state, &headers, RESERVATIONS_PATH, &body)?;
    let body: ReservationBody = serde_json::from_slice(&body)
        .map_err(|error| ServerError::BadRequest(format!("a captcha reservation: {error}")))?;
    Ok(Json(
        reserve_solve(&state, &org, &session, &body.site, &body.attempt_id).await?,
    ))
}

/// `POST /api/v1/browser-helpers/captcha-settlements` (module docs).
pub async fn post_settlement(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> ServerResult<Json<SettlementAnswer>> {
    let (org, session) = attested_helper(&state, &headers, SETTLEMENTS_PATH, &body)?;
    let body: SettlementBody = serde_json::from_slice(&body)
        .map_err(|error| ServerError::BadRequest(format!("a captcha settlement: {error}")))?;
    Ok(Json(settle_solve(&state, &org, &session, &body).await?))
}

/// The body of a re-enable.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReenableBody {
    /// The month (`YYYY-MM`); absent: this month.
    #[serde(default)]
    pub month: Option<String>,
}

/// `POST /api/v1/captcha-solvers/{provider}/reenable`: an administrator
/// (a person holding `org.change`, with the person credential) lifts the
/// provider's suspension for the organization in a month
/// (Browser-Command.md § "Solving a captcha", "Re-enabling a suspended
/// provider"). Audited as `captcha_provider_reenabled`.
// An axum handler: one argument per extractor.
#[allow(clippy::too_many_arguments)]
pub async fn post_reenable(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(provider): Path<String>,
    body: Option<Json<ReenableBody>>,
) -> ServerResult<Json<Value>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    require_person(
        &caller,
        "an agent's credential cannot re-enable a captcha solver",
    )?;
    if let Err(refusal) = crate::person_credential::require_person_ui_credential(
        &state,
        &headers,
        &method,
        "re-enabling a captcha solver",
    ) {
        return Err(ServerError::Forbidden(refusal));
    }
    if !caller_holds(&state, &tenant, &principal, RequestCategory::OrgChange).await {
        return Err(ServerError::Forbidden(
            "re-enabling a captcha solver needs the org.change grant".to_string(),
        ));
    }
    let month = match body.and_then(|Json(body)| body.month) {
        Some(month) => {
            let valid = month.len() == 7
                && month.as_bytes()[4] == b'-'
                && month.chars().enumerate().all(|(i, c)| i == 4 || c.is_ascii_digit());
            if !valid {
                return Err(ServerError::BadRequest("month must be YYYY-MM".to_string()));
            }
            month
        }
        None => ledger_month(Utc::now()),
    };
    let org_id = tenant.org_id().as_str().to_string();
    let lifted = CaptchaLedgerStore::new(state.db.pool())
        .reenable(
            &org_id,
            &provider,
            &month,
            &caller.id,
            Utc::now().timestamp_millis(),
        )
        .await
        .map_err(|e| ServerError::Internal(e.to_string()))?;
    if !lifted {
        return Err(ServerError::NotFound(format!(
            "the captcha solver {provider} is not suspended for {month}"
        )));
    }
    info!(
        target: "ah_audit",
        event = "captcha_provider_reenabled",
        org = %org_id,
        provider = %provider,
        month = %month,
        actor = %caller.id,
        "an administrator re-enabled a suspended captcha solver"
    );
    Ok(Json(
        json!({ "provider": provider, "month": month, "reenabled": true }),
    ))
}
