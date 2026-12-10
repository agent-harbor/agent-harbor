// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `/api/v1/session-snapshot-intents`: the resource intent of a retained ZFS
//! snapshot, written by the daemon for `ah agent fs snapshot` inside an
//! agent's sandbox (`specs/Encrypted-Chat-History-Database.md` § "Who loads
//! the daemon key", item 8, option (a)).
//!
//! The sandboxed process plans the snapshot and makes the ZFS call itself;
//! the daemon writes only the ledger rows around it, which live in
//! `daemon.sqlite`, a file the sandbox never opens. The protocol, what the
//! routes accept and why no teardown fence is held across the ZFS call are in
//! `ah_snapshot_service::session_intents`, which is the client.
//!
//! - `POST /session-snapshot-intents` commits a retained snapshot's intent
//!   (R1), or answers the one its token already names.
//! - `GET /session-snapshot-intents/{token}` reads it.
//! - `POST /session-snapshot-intents/{token}/allocated` records the identity
//!   (R2); it must be the planned name.
//! - `POST /session-snapshot-intents/{token}/terminating` and
//!   `…/terminated` close it; `terminated` only from `terminating`, after the
//!   caller confirmed the snapshot absent.
//!
//! Only the session capability token admits a request
//! (`crate::data_auth::is_session_ledger_route`), and only intents of the
//! retained-snapshot kind are ever touched: a token of another kind of
//! intent answers `404`, as an unknown one does.

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
};

use crate::data_auth::DataPrincipal;
use crate::error::ServerError;
use crate::state::AppState;
use ah_local_db::{ResourceIntent, ResourceIntentState, ResourceIntentStore};
use ah_snapshot_service::session_intents::{
    AllocatedRequest, IntentRecord, IntentTransition, RETAINED_SNAPSHOT_KIND,
    RetainedSnapshotIntentPlan,
};

/// The session the data-auth layer authenticated the token of.
fn session_of(principal: Option<axum::Extension<DataPrincipal>>) -> Result<String, ServerError> {
    match principal.map(|axum::Extension(principal)| principal) {
        Some(DataPrincipal::AgentSession { session_id, .. }) if !session_id.is_empty() => {
            Ok(session_id)
        }
        _ => Err(ServerError::DataAuthRequired(
            "this route needs the session's capability token".to_string(),
        )),
    }
}

/// The host's ledger (`crate::resource_ledger`): the daemon's file, never a
/// hub's PostgreSQL database.
fn store(state: &AppState) -> Result<ResourceIntentStore, ServerError> {
    Ok(ResourceIntentStore::new(
        crate::resource_ledger::require(state)?.pool(),
    ))
}

fn ledger_error(what: &str, error: impl std::fmt::Display) -> ServerError {
    ServerError::Internal(format!("{what}: {error}"))
}

/// The retained-snapshot intent of `token`; `404` for none, or for an intent
/// of another kind.
async fn retained_intent(
    store: &ResourceIntentStore,
    token: &str,
) -> Result<ResourceIntent, ServerError> {
    match store.get_by_token(token).await {
        Ok(Some(intent)) if intent.resource_kind == RETAINED_SNAPSHOT_KIND => Ok(intent),
        Ok(_) => Err(ServerError::NotFound(
            "no retained snapshot's intent has this token".to_string(),
        )),
        Err(error) => Err(ledger_error("read the resource intent", error)),
    }
}

/// `POST /api/v1/session-snapshot-intents`.
pub async fn commit(
    State(state): State<AppState>,
    principal: Option<axum::Extension<DataPrincipal>>,
    body: Bytes,
) -> Result<Json<IntentRecord>, ServerError> {
    let session = session_of(principal)?;
    let plan: RetainedSnapshotIntentPlan = serde_json::from_slice(&body).map_err(|error| {
        ServerError::BadRequest(format!("not a retained snapshot's plan: {error}"))
    })?;
    plan.validate().map_err(ServerError::BadRequest)?;
    let store = store(&state)?;
    let ledger_plan = plan.to_ledger_plan();
    if let Some(existing) = store
        .get_by_token(&plan.idempotency_token)
        .await
        .map_err(|error| ledger_error("read the resource intent", error))?
    {
        // Idempotent: the plan's token already names its intent. A different
        // intent under the same token is refused rather than overwritten.
        if existing.resource_kind != RETAINED_SNAPSHOT_KIND
            || existing.branch_id != ledger_plan.branch_id
            || existing.planned_name != ledger_plan.planned_name
        {
            return Err(ServerError::BadRequest(
                "the token already names another resource intent".to_string(),
            ));
        }
        return Ok(Json(IntentRecord::from(&existing)));
    }
    store
        .ensure_branch(&ledger_plan.branch_id)
        .await
        .map_err(|error| ledger_error("commit the snapshot's branch", error))?;
    let intent = store
        .commit_intent(&ledger_plan)
        .await
        .map_err(|error| ledger_error("commit the snapshot's intent", error))?;
    tracing::info!(
        component = "ah-rest-server",
        operation = "session_snapshot_intent",
        session_id = %session,
        intent_id = %intent.id,
        planned_name = %intent.planned_name,
        "committed a retained snapshot's intent for a sandboxed session"
    );
    Ok(Json(IntentRecord::from(&intent)))
}

/// `GET /api/v1/session-snapshot-intents/{token}`.
pub async fn get(
    State(state): State<AppState>,
    principal: Option<axum::Extension<DataPrincipal>>,
    Path(token): Path<String>,
) -> Result<Json<IntentRecord>, ServerError> {
    session_of(principal)?;
    let intent = retained_intent(&store(&state)?, &token).await?;
    Ok(Json(IntentRecord::from(&intent)))
}

/// `POST /api/v1/session-snapshot-intents/{token}/{transition}`.
pub async fn transition(
    State(state): State<AppState>,
    principal: Option<axum::Extension<DataPrincipal>>,
    Path((token, transition)): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<IntentRecord>, ServerError> {
    let session = session_of(principal)?;
    let transition = IntentTransition::from_segment(&transition).ok_or_else(|| {
        ServerError::NotFound(format!(
            "a snapshot's intent moves to `allocated`, `terminating` or `terminated`, not \
             `{transition}`"
        ))
    })?;
    let store = store(&state)?;
    let intent = retained_intent(&store, &token).await?;
    let moved = match transition {
        IntentTransition::Allocated => {
            let request: AllocatedRequest = serde_json::from_slice(&body).map_err(|error| {
                ServerError::BadRequest(format!("an allocation names its identity: {error}"))
            })?;
            if request.identity != intent.planned_name {
                return Err(ServerError::BadRequest(
                    "the allocated identity is not the planned snapshot".to_string(),
                ));
            }
            if !matches!(
                intent.state,
                ResourceIntentState::Creating
                    | ResourceIntentState::Running
                    | ResourceIntentState::Failed
            ) {
                return Err(ServerError::BadRequest(format!(
                    "the intent is {}; only a live intent records its allocation",
                    intent.state.as_db_str()
                )));
            }
            store
                .record_identity(&intent.id, &request.identity)
                .await
                .map_err(|error| ledger_error("record the snapshot's identity", error))?
        }
        IntentTransition::Terminating => store
            .mark_terminating(&intent.id)
            .await
            .map_err(|error| ledger_error("mark the snapshot's intent terminating", error))?,
        IntentTransition::Terminated => {
            // Confirm-before-terminal: the caller confirmed the snapshot
            // absent between `terminating` and this call, which is the only
            // order this route admits.
            if intent.state != ResourceIntentState::Terminating {
                return Err(ServerError::BadRequest(format!(
                    "the intent is {}; it is closed only from terminating, once the snapshot \
                     is confirmed absent",
                    intent.state.as_db_str()
                )));
            }
            store
                .mark_terminated(&intent.id, true)
                .await
                .map_err(|error| ledger_error("close the snapshot's intent", error))?
        }
    };
    tracing::info!(
        component = "ah-rest-server",
        operation = "session_snapshot_intent",
        session_id = %session,
        intent_id = %moved.id,
        state = moved.state.as_db_str(),
        "moved a retained snapshot's intent for a sandboxed session"
    );
    Ok(Json(IntentRecord::from(&moved)))
}
