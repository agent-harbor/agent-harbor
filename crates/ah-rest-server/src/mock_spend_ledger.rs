// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock-control route for the budget approval card's WebUI e2e
//! (`specs/Spend-Circuit-Breakers.md`, milestone M5).
//!
//! `POST /__mock__/spend-turns` records settled turns in the mock server's
//! real spend ledger through [`ah_local_db::SpendLedgerStore::record_turn`],
//! the call the proxies' turn gate makes after a turn settles
//! (`ah_spend_gate::SpendGate::settle`), under the session's organization. The mock server runs no proxy, so
//! this route stands in for it; the Smart Inbox then reads the tripped
//! window's breakdown from the ledger with the production query.
//!
//! Mounted only on the mock server, next to
//! [`crate::mock_account_limits::mock_account_limits_router`], under the same
//! gate (`AppState::mock_control_state`), which a real server never sets.

use ah_domain_types::spend::SpendTurnUsage;
use ah_local_db::{SpendLedgerStore, SpendTurn, SpendTurnScopes};
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;

use crate::state::AppState;

/// One settled turn to record.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MockSpendTurn {
    /// The session; the turn is recorded under its organization, as the
    /// budget pause reads it (`spend_dispatch::session_tenant`).
    pub session_id: String,
    #[serde(default)]
    pub campaign_id: Option<String>,
    #[serde(default)]
    pub team_id: Option<String>,
    pub role: String,
    pub request_id: String,
    pub model: String,
    #[serde(default)]
    pub usage: SpendTurnUsage,
    /// `None` records an unpriced turn.
    #[serde(default)]
    pub cost_microdollars: Option<u64>,
    /// When it settled; now when absent.
    #[serde(default)]
    pub recorded_at_ms: Option<i64>,
}

/// `POST /__mock__/spend-turns`: `{ "turns": [...] }`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MockSpendTurns {
    pub turns: Vec<MockSpendTurn>,
}

async fn record_spend_turns(
    State(state): State<AppState>,
    Json(body): Json<MockSpendTurns>,
) -> Response {
    let store = SpendLedgerStore::new(state.db.pool());
    let mut recorded = 0usize;
    for turn in body.turns {
        let session = match state.session_store.get_session(&turn.session_id).await {
            Ok(Some(internal)) => internal.session,
            Ok(None) => {
                return (
                    StatusCode::NOT_FOUND,
                    format!("session {} not found", turn.session_id),
                )
                    .into_response();
            }
            Err(error) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response();
            }
        };
        let org_id = match crate::spend_dispatch::session_tenant(&session) {
            Ok(tenant) => tenant.org_id().as_str().to_string(),
            Err(error) => {
                return (StatusCode::BAD_REQUEST, error.to_string()).into_response();
            }
        };
        let result = store
            .record_turn(&SpendTurn {
                scopes: SpendTurnScopes {
                    org_id,
                    team_id: turn.team_id,
                    campaign_id: turn.campaign_id,
                    session_id: turn.session_id,
                    role: turn.role,
                },
                request_id: turn.request_id,
                provider: "anthropic".to_string(),
                model: turn.model,
                credential_account: None,
                usage: turn.usage,
                cost_microdollars: turn.cost_microdollars,
                recorded_at_ms: turn
                    .recorded_at_ms
                    .unwrap_or_else(|| chrono::Utc::now().timestamp_millis()),
            })
            .await;
        match result {
            Ok(_) => recorded += 1,
            Err(error) => {
                return (
                    StatusCode::BAD_REQUEST,
                    format!("recording a spend turn: {error}"),
                )
                    .into_response();
            }
        }
    }
    Json(serde_json::json!({ "recorded": recorded })).into_response()
}

/// The spend ledger mock-control route; see the module documentation.
pub fn mock_spend_ledger_router() -> Router<AppState> {
    Router::new().route("/__mock__/spend-turns", post(record_spend_turns))
}
