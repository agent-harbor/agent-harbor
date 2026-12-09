// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HF4: the unknown-session cache ([`super`]), through the session scope
//! middleware as the hub applies it to every `/sessions/{id}/...` route.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_local_db::{DEFAULT_TENANT_ID, TeamContext, TenantContext};
use ah_rest_api_contract::SessionStatus;
use axum::http::StatusCode;
use tower::ServiceExt as _;

/// What a request may take when it reads nothing: with every connection
/// held, a request that reads waits far longer.
const BOUND: Duration = Duration::from_millis(100);

async fn file_state(dir: &std::path::Path) -> crate::state::AppState {
    let deps =
        crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
            .await
            .expect("mock dependencies");
    let mut state = deps.into_state();
    let url = format!("sqlite:{}", dir.join("hub.sqlite").display());
    state.db = Arc::new(
        ah_local_db::Database::open(&url, &Default::default())
            .await
            .expect("a file database"),
    );
    state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
        &state.db,
    )));
    state
}

async fn hold_all(pool: &sqlx::AnyPool) -> Vec<sqlx::pool::PoolConnection<sqlx::Any>> {
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await.expect("a connection"));
    }
    held
}

/// The event stream route behind the session scope middleware, with the
/// tenant the hub's outer layers set for a single-user caller.
fn events_app(state: &crate::state::AppState) -> axum::Router {
    axum::Router::new()
        .route(
            "/api/v1/sessions/:id/events",
            axum::routing::get(|| async { "reached" }),
        )
        .layer(axum::middleware::from_fn_with_state(
            Arc::new(state.clone()),
            crate::handlers::sessions::session_team_scope_middleware,
        ))
        .layer(axum::middleware::from_fn(
            |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                req.extensions_mut().insert(TenantContext::default());
                req.extensions_mut().insert(TeamContext::new(TenantContext::default(), None));
                next.run(req).await
            },
        ))
}

async fn events_status(app: &axum::Router, id: &str) -> StatusCode {
    app.clone()
        .oneshot(
            axum::http::Request::get(format!("/api/v1/sessions/{id}/events"))
                .body(axum::body::Body::empty())
                .expect("a request"),
        )
        .await
        .expect("a response")
        .status()
}

/// HF4: a gone session's id, polled again and again, is answered `404`
/// from memory after the first request found it unknown: twenty requests
/// with every main and read connection held each answer at once. A known
/// session is never answered from the cache: it still reads (with the
/// pools held it waits), and is served once they are free.
/// Revert check: without the cache each of the twenty waits for the pools.
///
/// @tag ah-rest-server
/// @tag performance
/// @tag unit
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_gone_sessions_repeated_requests_are_answered_404_with_no_read() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let known = "hf4-known-session";
    let gone = "hf4-gone-session";
    let state = file_state(tmp.path()).await;
    ah_local_db::test_insert_minimal_session_row(state.db.pool(), known, DEFAULT_TENANT_ID)
        .await
        .expect("a session row");
    let app = events_app(&state);

    assert_eq!(
        events_status(&app, gone).await,
        StatusCode::NOT_FOUND,
        "unknown"
    );
    assert_eq!(events_status(&app, known).await, StatusCode::OK, "known");

    let hits_before = super::hits();
    {
        let _main = hold_all(state.db.pool()).await;
        let _read = hold_all(state.db.read_pool()).await;
        for request in 0..20 {
            let status = tokio::time::timeout(BOUND, events_status(&app, gone))
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "request {request} waited for a connection: it was not answered from memory"
                    )
                });
            assert_eq!(status, StatusCode::NOT_FOUND);
        }
        assert!(
            super::hits() >= hits_before + 20,
            "every one from the cache"
        );
        assert!(
            tokio::time::timeout(BOUND, events_status(&app, known)).await.is_err(),
            "a known session is not answered from the cache: it reads"
        );
    }
    assert_eq!(
        events_status(&app, known).await,
        StatusCode::OK,
        "known, unaffected"
    );
}

/// HF4: a write of the id through the roster's feed (here, its row written
/// as ended, which enters no topic) ends its `404` from memory at once,
/// without waiting for the entry to expire.
///
/// @tag ah-rest-server
/// @tag unit
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_write_of_the_id_ends_its_404_from_memory() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let id = "hf4-written-later";
    let state = file_state(tmp.path()).await;
    let app = events_app(&state);
    assert_eq!(events_status(&app, id).await, StatusCode::NOT_FOUND);
    assert!(super::recently_unknown(DEFAULT_TENANT_ID, id), "remembered");

    ah_local_db::test_insert_minimal_session_row(state.db.pool(), id, DEFAULT_TENANT_ID)
        .await
        .expect("a session row");
    let topics = state.session_store.active_sessions().expect("topics");
    let mut row = crate::active_session::tests::session(id, SessionStatus::Completed);
    row.org_id = Some(DEFAULT_TENANT_ID.to_string());
    crate::roster::session_written(&topics, &row, &None, crate::roster::ManagerWrite::Unknown);
    assert!(topics.get(id).is_none(), "an ended row enters no topic");

    assert!(!super::recently_unknown(DEFAULT_TENANT_ID, id), "forgotten");
    assert_eq!(events_status(&app, id).await, StatusCode::OK);
}

/// HF4: a lookup that started before a write of the id is not remembered
/// (the write may be the session it did not find), and an entry answers
/// only in the organization it was found unknown in.
///
/// @tag ah-rest-server
/// @tag unit
#[test]
fn a_lookup_overtaken_by_a_write_is_not_remembered() {
    let id = "hf4-raced";
    let started = Instant::now();
    super::forget(id);
    super::remember(DEFAULT_TENANT_ID, id, started);
    assert!(!super::recently_unknown(DEFAULT_TENANT_ID, id), "overtaken");

    super::remember(DEFAULT_TENANT_ID, id, Instant::now());
    assert!(super::recently_unknown(DEFAULT_TENANT_ID, id));
    assert!(
        !super::recently_unknown("hf4-another-org", id),
        "its organization only"
    );
}
