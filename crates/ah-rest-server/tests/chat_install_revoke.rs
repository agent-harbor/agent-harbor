// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-network install-revoke integration tests.
//!
//! The email / IRC / Matrix / Zulip channel milestones each register a
//! `DELETE /api/v1/chat/{network}/install/{id}` route that marks the
//! `chat_org_installs` row revoked (and best-effort signals any running
//! per-install worker / homeserver `/logout`).  The M2/M3 channel
//! integration suites exercise the *install* (POST) side against live
//! fixtures, but never the revoke side over HTTP.  This focused suite
//! seeds an install row directly, boots a minimal in-process REST
//! server, issues the real `DELETE` request, and asserts:
//!
//! - `email_install_revoke_marks_row_revoked` — DELETE
//!   `/chat/email/install/{id}` returns 204 and clears the active row.
//! - `irc_install_revoke_marks_row_revoked` — DELETE
//!   `/chat/irc/install/{id}` returns 204 and clears the active row.
//! - `matrix_install_revoke_marks_row_revoked` — DELETE
//!   `/chat/matrix/install/{id}` returns 204 and clears the active row
//!   (no `platform_base_url` is seeded, so the best-effort `/logout`
//!   call is skipped).
//! - `zulip_install_revoke_marks_row_revoked` — DELETE
//!   `/chat/zulip/install/{id}` returns 204 and clears the active row.
//!
//! Each test uses the M2/M3 unique-temp-file SQLite fixture pattern
//! (`fresh_db_path`) — `:memory:` aliases across tests in the same
//! process via SQLite shared cache, which trips the per-tenant DEK
//! layer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    EMAIL_CHANNEL_TYPE, IRC_CHANNEL_TYPE, MATRIX_CHANNEL_TYPE, ZULIP_CHANNEL_TYPE,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::state::AppState;

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_chat_revoke_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

/// Seed one channel + active install row for `channel_type` and return
/// its numeric install id.  No `platform_base_url` is set so revoke
/// handlers that attempt a best-effort logout (Matrix) skip the call.
async fn seed_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    channel_type: &str,
) -> i64 {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: channel_type.to_string(),
                chat_id: None,
                token: Some("placeholder".to_string()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None,
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .expect("create channels row");

    let install = install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: channel_type.to_string(),
            platform_org_id: format!("{channel_type}-org"),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: None,
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");

    install.id
}

/// Boot a minimal in-process REST server and return its state + bound
/// address + serve task.
async fn boot() -> (AppState, std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    (state, addr, serve)
}

/// Shared body: seed a `{network}` install, DELETE it over HTTP, assert
/// 204 + the row is no longer active and carries `revoked_at`.
async fn revoke_install_marks_row_revoked(network: &str, channel_type: &str) {
    let _ = tracing_subscriber::fmt::try_init();

    let (state, addr, serve) = boot().await;

    let install_id = seed_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        channel_type,
    )
    .await;

    // Sanity: the row is active before revoke.
    let before = state
        .chat_org_installs
        .get_by_id(install_id)
        .await
        .expect("get_by_id before")
        .expect("install row present before revoke");
    assert!(before.is_active(), "{network} install should start active");

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/{network}/install/{install_id}");
    let resp = http.delete(&url).send().await.expect("DELETE install");
    assert_eq!(
        resp.status().as_u16(),
        204,
        "{network} revoke should return 204 No Content"
    );

    let after = state
        .chat_org_installs
        .get_by_id(install_id)
        .await
        .expect("get_by_id after")
        .expect("install row still present after revoke");
    assert!(
        !after.is_active(),
        "{network} install should be inactive after revoke"
    );
    assert!(
        after.revoked_at.is_some(),
        "{network} install should carry revoked_at after revoke"
    );

    // Revoke is idempotent — a second DELETE still returns 204.
    let resp2 = http.delete(&url).send().await.expect("DELETE install again");
    assert_eq!(
        resp2.status().as_u16(),
        204,
        "{network} repeat revoke should still return 204"
    );

    serve.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn email_install_revoke_marks_row_revoked() {
    revoke_install_marks_row_revoked("email", EMAIL_CHANNEL_TYPE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn irc_install_revoke_marks_row_revoked() {
    revoke_install_marks_row_revoked("irc", IRC_CHANNEL_TYPE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn matrix_install_revoke_marks_row_revoked() {
    revoke_install_marks_row_revoked("matrix", MATRIX_CHANNEL_TYPE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn zulip_install_revoke_marks_row_revoked() {
    revoke_install_marks_row_revoked("zulip", ZULIP_CHANNEL_TYPE).await;
}
