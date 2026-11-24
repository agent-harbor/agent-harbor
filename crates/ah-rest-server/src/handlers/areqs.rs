// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/areqs` and the operator's decisions on proposed AREQs
//! (`specs/REST-Service/API.md` § AREQ Ledger; `specs/Manager-Agent.md`
//! § Approving, rewording and rejecting).
//!
//! The ledger is the server's [`crate::areq_ledger::AreqLedgerService`].
//! Reword, approve and reject write the proposal's record and recompute, so
//! the response already shows the new stage. They need the operator's
//! authority (an organization `owner` or `operator`): the Manager may not
//! approve (`FM-AREQ41`; "approval is the operator's").

use std::sync::Arc;

use ah_areq_ledger::AreqFilter;
use ah_areq_ledger::ops;
use ah_rest_api_contract::areq_ledger::{
    AreqEntry, AreqListResponse, AreqRejectRequest, AreqRewordRequest, AreqStage,
};
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::HeaderMap;
use axum::{Extension, Json};
use chrono::Utc;
use serde::de::DeserializeOwned;

use crate::areq_ledger::record_key;
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// Parse the list filters. `stage` may repeat and may be comma-separated;
/// the booleans are `true` or absent.
pub fn parse_filter(raw: Option<&str>) -> ServerResult<AreqFilter> {
    let mut filter = AreqFilter::default();
    let flag = |name: &str, value: &str| match value {
        "true" | "1" | "" => Ok(true),
        "false" | "0" => Ok(false),
        other => Err(ServerError::BadRequest(format!(
            "`{name}` is true or false, not `{other}`"
        ))),
    };
    for (name, value) in url::form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
        match name.as_ref() {
            "stage" => {
                for stage in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let parsed = AreqStage::parse(stage).ok_or_else(|| {
                        ServerError::BadRequest(format!("unknown stage `{stage}`"))
                    })?;
                    filter.stages.push(parsed);
                }
            }
            "repo" => filter.repo = Some(value.into_owned()),
            "conversation" => filter.conversation = Some(value.into_owned()),
            "undelivered" => filter.undelivered = flag("undelivered", &value)?,
            "approvedByPolicy" => filter.approved_by_policy = flag("approvedByPolicy", &value)?,
            "branch" => filter.branch = Some(value.into_owned()),
            "stuck" => filter.stuck = flag("stuck", &value)?,
            "global" => filter.global = flag("global", &value)?,
            "q" => filter.query = Some(value.into_owned()).filter(|q| !q.trim().is_empty()),
            // Read by `list_areqs`; it only asks for a recomputation.
            "refresh" => {
                flag("refresh", &value)?;
            }
            other => {
                return Err(ServerError::BadRequest(format!("unknown filter `{other}`")));
            }
        }
    }
    Ok(filter)
}

/// `GET /api/v1/areqs`
pub async fn list_areqs(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> ServerResult<Json<AreqListResponse>> {
    let filter = parse_filter(query.as_deref())?;
    // `refresh=true` recomputes before answering: `ah agent areq propose`
    // asks for it after writing a record, so the proposal is in the ledger
    // when the command returns (FM15), without waiting for the timer.
    let refresh = url::form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes())
        .any(|(name, value)| name == "refresh" && matches!(value.as_ref(), "true" | "1" | ""));
    let ledger = if refresh {
        state.config.areq_ledger.refresh().await?
    } else {
        state.config.areq_ledger.current().await?
    };
    Ok(Json(filter.apply(&ledger)))
}

fn find(ledger: &AreqListResponse, key: &str) -> ServerResult<AreqEntry> {
    ledger
        .items
        .iter()
        .find(|e| e.key == key)
        .cloned()
        .ok_or_else(|| ServerError::NotFound(format!("no AREQ `{key}`")))
}

/// `GET /api/v1/areqs/{key}`
pub async fn get_areq(
    State(state): State<AppState>,
    Path(key): Path<String>,
) -> ServerResult<Json<AreqEntry>> {
    let ledger = state.config.areq_ledger.current().await?;
    Ok(Json(find(&ledger, &key)?))
}

/// Approve, reject and reword are the operator's: an organization owner or
/// operator, and never a request carrying an agent session's credential
/// (agent-upgrades P3, 2026-11-18), even where the deployment makes every
/// local caller the owner.
fn require_operator(
    principal: &AuthenticatedTenantPrincipal,
    headers: &HeaderMap,
) -> ServerResult<()> {
    if crate::data_auth::presents_agent_credential(headers) {
        return Err(ServerError::Forbidden(
            "an agent session may not decide on an AREQ: that is the operator's".into(),
        ));
    }
    if principal.can_access_org_level_resources() {
        Ok(())
    } else {
        Err(ServerError::Forbidden(
            "deciding on an AREQ is the operator's: an organization owner or operator".into(),
        ))
    }
}

/// An optional JSON body: empty means the default.
fn optional_body<T: DeserializeOwned + Default>(body: &Bytes) -> ServerResult<T> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(body)
        .map_err(|e| ServerError::BadRequest(format!("invalid JSON body: {e}")))
}

/// The entry `key` names after a write, from the recomputed ledger. An
/// approved proposal keeps its key until its spec edit lands.
fn after_write(ledger: &Arc<AreqListResponse>, key: &str) -> ServerResult<Json<AreqEntry>> {
    Ok(Json(find(ledger, key)?))
}

/// `PATCH /api/v1/areqs/{key}`: reword a proposed AREQ.
pub async fn reword_areq(
    State(state): State<AppState>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    headers: HeaderMap,
    Path(key): Path<String>,
    Json(body): Json<AreqRewordRequest>,
) -> ServerResult<Json<AreqEntry>> {
    require_operator(&principal, &headers)?;
    let record = record_key(&key).map_err(crate::areq_ledger::op_error)?;
    let (_, ledger) = state
        .config
        .areq_ledger
        .write(move |root, _| {
            ops::reword(root, &record, body.title.as_deref(), body.text.as_deref())
        })
        .await?;
    after_write(&ledger, &key)
}

/// `POST /api/v1/areqs/{key}/approve`, optionally as reworded.
pub async fn approve_areq(
    State(state): State<AppState>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    headers: HeaderMap,
    Path(key): Path<String>,
    body: Bytes,
) -> ServerResult<Json<AreqEntry>> {
    require_operator(&principal, &headers)?;
    let reword: AreqRewordRequest = optional_body(&body)?;
    let record = record_key(&key).map_err(crate::areq_ledger::op_error)?;
    let (_, ledger) = state
        .config
        .areq_ledger
        .write(move |root, input| {
            let approved = ops::approve(
                root,
                input,
                &record,
                reword.title.as_deref(),
                reword.text.as_deref(),
                Utc::now(),
            )?;
            // Prepare the spec edit on its branch now (a local commit, no
            // push); `ah agent areq land` hands it to the landing queue or a
            // pull request. A failure is shown on the AREQ, and the approval
            // stands.
            if let Err(error) = ah_areq_ledger::landing::prepare(root, input, &approved.key) {
                tracing::warn!(key = %approved.key.ledger_key(), %error, "could not prepare the approved AREQ's spec edit");
                ah_areq_ledger::landing::note_failure(root, &approved.key, &error.to_string())?;
            }
            Ok(approved)
        })
        .await?;
    after_write(&ledger, &key)
}

/// `POST /api/v1/areqs/{key}/reject`
pub async fn reject_areq(
    State(state): State<AppState>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    headers: HeaderMap,
    Path(key): Path<String>,
    body: Bytes,
) -> ServerResult<Json<AreqEntry>> {
    require_operator(&principal, &headers)?;
    let request: AreqRejectRequest = optional_body(&body)?;
    let record = record_key(&key).map_err(crate::areq_ledger::op_error)?;
    let (_, ledger) = state
        .config
        .areq_ledger
        .write(move |root, _| ops::reject(root, &record, request.reason.as_deref(), Utc::now()))
        .await?;
    after_write(&ledger, &key)
}

#[derive(Debug, serde::Deserialize)]
pub struct ActiveBranchesQuery {
    /// `active` (the default: branches with a running or planned campaign
    /// or a live session) or `all`.
    pub state: Option<String>,
}

/// `GET /api/v1/active-branches`, and its deprecated alias
/// `GET /api/v1/initiatives` (`specs/REST-Service/API.md` § Active
/// branches): each active branch with per-campaign progress.
pub async fn list_active_branches(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<ActiveBranchesQuery>,
) -> ServerResult<Json<ah_rest_api_contract::areq_ledger::ActiveBranchListResponse>> {
    use ah_areq_ledger::active_branches::BranchStates;
    let states = match query.state.as_deref() {
        None | Some("") | Some("active") => BranchStates::Active,
        Some("all") => BranchStates::All,
        Some(other) => {
            return Err(ServerError::BadRequest(format!(
                "`state` is active or all, not `{other}`"
            )));
        }
    };
    let response = state.config.areq_ledger.active_branches(states).await?;
    Ok(Json(response))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_parse_repeated_and_comma_separated_stages() {
        let filter = parse_filter(Some(
            "stage=proposed&stage=approved,planned&undelivered=true&repo=a&q=ledger&approvedByPolicy=true&branch=manager-ux",
        ))
        .unwrap();
        assert!(filter.approved_by_policy);
        assert_eq!(filter.branch.as_deref(), Some("manager-ux"));
        assert_eq!(
            filter.stages,
            vec![AreqStage::Proposed, AreqStage::Approved, AreqStage::Planned]
        );
        assert!(filter.undelivered);
        assert_eq!(filter.repo.as_deref(), Some("a"));
        assert_eq!(filter.query.as_deref(), Some("ledger"));
        assert_eq!(parse_filter(None).unwrap(), AreqFilter::default());
    }

    #[test]
    fn unknown_filters_and_stages_are_bad_requests() {
        assert!(parse_filter(Some("stage=merged into agents")).is_err());
        assert!(parse_filter(Some("colour=red")).is_err());
        assert!(parse_filter(Some("stuck=maybe")).is_err());
    }
}
