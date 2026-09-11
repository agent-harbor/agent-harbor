// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(dead_code)]

use std::{path::PathBuf, sync::Arc};

use ah_rest_server::{
    Server, ServerConfig,
    config::AcpConfig,
    dependencies::TaskController,
    mock_dependencies::{MockServerDependencies, ScenarioPlaybackOptions},
    models::DatabaseSessionStore,
};
use tempfile::TempDir;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, handshake::client::Request};

/// Set a unique socket directory for this test process to avoid cross-test UDS collisions.
pub fn set_unique_socket_dir() -> TempDir {
    let dir = TempDir::new().expect("tmpdir");
    std::env::set_var("AH_SOCKET_DIR", dir.path());
    dir
}

/// Default test configuration shared by ACP integration tests.
///
/// Uses port 0 for both REST and ACP listeners so the OS assigns free ports,
/// avoiding TOCTOU races from the previous bind-drop-rebind pattern.
fn base_config() -> ServerConfig {
    let acp_cfg = AcpConfig {
        enabled: true,
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        ..AcpConfig::default()
    };

    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        enable_cors: true,
        api_key: Some("secret".into()),
        acp: acp_cfg,
        ..ServerConfig::default()
    }
}

/// Spawn an ACP-enabled server with optional config mutation and optional scenario playback.
pub async fn spawn_acp_server(
    configure: impl FnOnce(&mut ServerConfig),
    scenario: Option<ScenarioPlaybackOptions>,
) -> (String, JoinHandle<()>) {
    let mut config = base_config();
    configure(&mut config);
    let uses_scenario_store = scenario.is_some();

    let deps = match scenario {
        Some(options) => MockServerDependencies::with_options(config.clone(), options)
            .await
            .expect("deps"),
        None => MockServerDependencies::new(config.clone()).await.expect("deps"),
    };

    let mut state = deps.into_state();
    if !uses_scenario_store {
        // ACP prompt requests exercise the production durable-delivery
        // boundary. The mock-control session store intentionally has no SQL
        // delivery-operation store, so using it here would test an impossible
        // production configuration and make every prompt fail before send.
        let durable_session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&state.db)));
        state.session_store = durable_session_store.clone();
        state.background_session_store = durable_session_store;
    }

    let server = Server::with_state(config, state).await.expect("server");
    let acp_addr = server.acp_bind_addr().expect("ACP gateway should be bound");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });
    let acp_url = format!("ws://{}/acp/v1/connect", acp_addr);
    (acp_url, handle)
}

/// Convenience: spawn with defaults.
pub async fn spawn_acp_server_basic() -> (String, JoinHandle<()>) {
    spawn_acp_server(|_| {}, None).await
}

/// Spawn an ACP-enabled server with an explicit task controller.
pub async fn spawn_acp_server_with_controller(
    controller: Arc<dyn TaskController>,
) -> (
    String,
    JoinHandle<()>,
    Arc<dyn ah_rest_server::models::SessionStore>,
) {
    spawn_acp_server_with_controller_config(controller, |_| {}).await
}

/// Spawn an ACP-enabled server with an explicit task controller and config mutation.
pub async fn spawn_acp_server_with_controller_config(
    controller: Arc<dyn TaskController>,
    configure: impl FnOnce(&mut ServerConfig),
) -> (
    String,
    JoinHandle<()>,
    Arc<dyn ah_rest_server::models::SessionStore>,
) {
    let mut config = base_config();
    configure(&mut config);
    let deps = MockServerDependencies::new(config.clone()).await.expect("deps");
    let mut state = deps.into_state();
    // Prompt-delivery tests exercise the production durable inbox contract,
    // which an intentionally ephemeral MockControlSessionStore cannot provide.
    // Keep the mock server's surrounding dependencies but use its real local DB
    // for authoritative session rows and delivery operations.
    let durable_session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&state.db)));
    state.session_store = durable_session_store.clone();
    state.background_session_store = durable_session_store;
    state.task_controller = Some(controller);
    let session_store = Arc::clone(&state.session_store);

    let server = Server::with_state(config, state).await.expect("server");
    let acp_addr = server.acp_bind_addr().expect("ACP gateway should be bound");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });
    (
        format!("ws://{acp_addr}/acp/v1/connect"),
        handle,
        session_store,
    )
}

/// Convenience: spawn with connection limit.
pub async fn spawn_acp_server_with_limit(limit: usize) -> (String, JoinHandle<()>) {
    spawn_acp_server(|cfg| cfg.acp.connection_limit = limit, None).await
}

/// Convenience: spawn with a single scenario fixture.
pub async fn spawn_acp_server_with_scenario(fixture: PathBuf) -> (String, JoinHandle<()>) {
    // Allow scenario playback to stay connected briefly after timeline for assertions.
    spawn_acp_server(
        |cfg| {
            cfg.acp.connection_limit = 10; // sane default for scenario playback
        },
        Some(ScenarioPlaybackOptions {
            scenario_files: vec![fixture],
            speed_multiplier: 0.1,
            linger_after_timeline_secs: Some(1.0),
            symbols: None,
        }),
    )
    .await
}

pub fn acp_request_with_api_key(acp_url: &str) -> Request {
    acp_request_with_authorization(acp_url, "ApiKey secret")
}

pub fn acp_request_with_bearer(acp_url: &str, token: &str) -> Request {
    acp_request_with_authorization(acp_url, &format!("Bearer {token}"))
}

fn acp_request_with_authorization(acp_url: &str, authorization: &str) -> Request {
    let mut request = acp_url.into_client_request().expect("valid ACP WebSocket URL");
    request.headers_mut().insert(
        "Authorization",
        authorization.parse().expect("valid Authorization header"),
    );
    request
}
