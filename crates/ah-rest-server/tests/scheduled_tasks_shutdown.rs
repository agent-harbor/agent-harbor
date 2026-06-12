// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Phase S.4 follow-on: verify the Runner's shutdown channel is
//! wired through `Server::with_state` into `AppState`.
//!
//! Previously `Server::with_state` dropped `RunnerHandle::shutdown_tx`
//! immediately (the comment in `server.rs` documented the rationale).
//! Now the sender is stashed on `AppState::scheduled_tasks_shutdown_tx`
//! and consumed by `Server::shutdown_scheduled_tasks_runner` so a
//! SIGTERM-driven shutdown signals the Runner to exit gracefully.
//!
//! Why a separate file: these tests don't boot a full server (we don't
//! need a live HTTP port for what we're asserting), they just exercise
//! the AppState plumbing + `Server::shutdown_scheduled_tasks_runner`
//! idempotency directly.

use std::sync::atomic::{AtomicU64, Ordering};

use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_scheduled_tasks_shutdown_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

async fn build_server() -> (Server, sqlx::AnyPool) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let pool = state.db.pool().clone();
    let server = Server::with_state(config, state).await.expect("server");
    (server, pool)
}

#[tokio::test(flavor = "multi_thread")]
async fn server_with_state_wires_runner_shutdown_into_app_state() {
    // After `Server::with_state` returns, the scheduled-tasks shutdown
    // channel must be populated -- the Runner was spawned during boot
    // and its handle.shutdown_tx stashed on AppState (previously the
    // sender was dropped, breaking SIGTERM-driven shutdown).
    let (server, _pool) = build_server().await;
    let bound = server.bind().await.expect("bind");
    let handle = bound.scheduled_tasks_shutdown_handle();
    let present = handle.lock().unwrap().is_some();
    assert!(
        present,
        "Server::with_state must wire the Runner's shutdown_tx into AppState; \
         scheduled_tasks_shutdown_tx slot was empty",
    );

    // BoundServer::shutdown_scheduled_tasks_runner takes the sender
    // and fires it.  The slot transitions to None.
    bound.shutdown_scheduled_tasks_runner();
    let after = handle.lock().unwrap().is_some();
    assert!(
        !after,
        "shutdown_scheduled_tasks_runner must consume the sender (idempotency token)",
    );

    // A second call is a no-op (the sender is already gone) -- this
    // is important so SIGTERM + ctrl-C handlers can both safely
    // invoke the method without racing.
    bound.shutdown_scheduled_tasks_runner();
    let still_none = handle.lock().unwrap().is_some();
    assert!(!still_none, "second shutdown call must remain a no-op");
}
