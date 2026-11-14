// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! A session-scoped identity never outlives its session's deadline
//! (Executor-Enrollment.md §3.1.1, "The phased plan", K2, decision D5; Batch
//! K2b): a session-scoped SVID's `not_after` is the earlier of the ordinary
//! lifetime and the session's deadline; none is issued, and none renewed,
//! once the deadline has passed.
//!
//! The handlers are driven directly, as `executor_self_enroll.rs` does, so the
//! issuance rows are written by production code.

use ah_local_db::{IssuedSvidRow, IssuedSvidStore, SvidSessionScope};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::enrollment::tokens::BootstrapTokenScope;
use ah_rest_server::handlers::executor_enrollment::{
    EnrollRequest, EnrollResponse, RotationError, enroll, rotate_svid_by_serial,
};
use ah_rest_server::mock_dependencies::MockServerDependencies;
use ah_rest_server::state::AppState;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::de::DeserializeOwned;

const ORG: &str = "7c1d2e3f-4a5b-4c6d-8e9f-0a1b2c3d4e5f";

async fn enrollment_state() -> AppState {
    let mut config = ServerConfig::default();
    config.platform.byo_executor_enabled = true;
    config.platform.executor_gateway_url = Some("https://exec.agent-harbor.test:443".to_string());
    MockServerDependencies::new(config).await.expect("mock deps").into_state()
}

async fn body_of<T: DeserializeOwned>(response: axum::response::Response) -> T {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|e| panic!("decode body {}: {e}", String::from_utf8_lossy(&bytes)))
}

/// Redeem `token` at `POST /api/v1/executors/enroll`.
async fn redeem(state: &AppState, token: &str) -> axum::response::Response {
    enroll(
        State(state.clone()),
        Json(EnrollRequest {
            method: "jwt_token".to_string(),
            proof: serde_json::json!({ "token": token }),
            vm_id_hint: None,
        }),
    )
    .await
}

async fn issuance(state: &AppState, serial: &str) -> IssuedSvidRow {
    IssuedSvidStore::new(state.db.pool())
        .get_by_serial(serial)
        .await
        .expect("read the issuance")
        .expect("the issuance exists")
}

fn session_scope(session_id: &str, deadline: i64) -> BootstrapTokenScope {
    BootstrapTokenScope {
        vm_id: format!("vm-{session_id}"),
        org_id: ORG.to_string(),
        team_id: None,
        owner_user_id: None,
        project_id: None,
        session: Some(SvidSessionScope {
            session_id: session_id.to_string(),
            lease_id: Some(format!("lease-{session_id}")),
            deadline: Some(deadline),
        }),
        feature_set_hint: Vec::new(),
        expires_at: None,
        managed: None,
    }
}

async fn insert_live_session(state: &AppState, session_id: &str) {
    sqlx::query(
        "INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, 'running', ?, ?)",
    )
    .bind(session_id)
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(ORG)
    .execute(state.db.pool())
    .await
    .expect("insert the session");
}

/// D5: a session-scoped SVID's `not_after` is the earlier of the configured
/// lifetime (none by default; Identity-Lifetimes.md) and its session's
/// deadline; a renewal is capped the same
/// way; and nothing is issued for a session past its deadline, neither a
/// first SVID (`401 session_deadline_passed`) nor a renewal.
#[tokio::test]
async fn a_session_scoped_svid_never_outlives_its_sessions_deadline() {
    let state = enrollment_state().await;
    let service = state.enrollment_service.clone().expect("enrollment service");
    let now = chrono::Utc::now().timestamp();

    // A deadline ten minutes out caps the SVID well under an hour.
    insert_live_session(&state, "session-capped").await;
    let deadline = now + 600;
    let token = service
        .token_issuer
        .mint(session_scope("session-capped", deadline))
        .expect("mint");
    let response = redeem(&state, &token.token).await;
    assert_eq!(response.status(), StatusCode::OK);
    let svid: EnrollResponse = body_of(response).await;
    assert!(
        svid.not_after_unix <= deadline,
        "not_after {} must not pass the deadline {deadline}",
        svid.not_after_unix
    );
    let row = issuance(&state, &svid.serial_hex).await;
    assert!(row.expires_at <= deadline, "{row:?}");
    assert_eq!(
        row.session.as_ref().and_then(|s| s.deadline),
        Some(deadline)
    );
    let renewed = rotate_svid_by_serial(&service, ORG, &svid.serial_hex).await.expect("renew");
    assert!(
        renewed.not_after_unix <= deadline,
        "the renewal is capped too"
    );
    assert_eq!(
        issuance(&state, &renewed.serial_hex).await.session,
        row.session,
        "the renewal keeps the session and its deadline"
    );

    // Past the deadline, no first SVID.
    let late = service.token_issuer.mint(session_scope("session-late", now - 1)).expect("mint");
    let response = redeem(&state, &late.token).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body: serde_json::Value = body_of(response).await;
    assert_eq!(body["error"], "session_deadline_passed", "{body}");

    // Past the deadline, no renewal either, even of an SVID whose own expiry
    // is still ahead and whose session is still live.
    insert_live_session(&state, "session-overdue").await;
    IssuedSvidStore::new(state.db.pool())
        .record_issued(&IssuedSvidRow {
            serial_hex: "overdue01".to_string(),
            tenant: ORG.to_string(),
            team_id: None,
            owner_user_id: None,
            project: None,
            vm_id: "vm-session-overdue".to_string(),
            spiffe_id: service.spiffe_id_for_vm("vm-session-overdue"),
            issued_at: now - 100,
            expires_at: now + 3_000,
            revoked_at: None,
            session: Some(SvidSessionScope {
                session_id: "session-overdue".to_string(),
                lease_id: Some("lease-session-overdue".to_string()),
                deadline: Some(now - 5),
            }),
            managed: None,
        })
        .await
        .expect("record an SVID whose session is overdue");
    assert!(
        matches!(
            rotate_svid_by_serial(&service, ORG, "overdue01").await,
            Err(RotationError::SessionDeadlinePassed)
        ),
        "no renewal past the session's deadline"
    );
}
