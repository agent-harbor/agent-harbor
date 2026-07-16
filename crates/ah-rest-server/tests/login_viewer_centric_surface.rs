// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive-Login-Requests **M5** acceptance:
//! `e2e_headless_requester_viewer_gets_remote_view`.
//!
//! A headless requester (a cloud step with no display) raises a `LoginRequest`
//! over the real REST resource. When the user opens the Inbox item, the
//! `GET /login-requests/{id}/surface` endpoint chooses the surface KIND from the
//! **viewer's** environment, not the requester's:
//!
//! - a remote/browser viewer (the hosted common case) is served a
//!   viewer-reachable `RemoteView` surface with the request-scoped `/novnc/`
//!   handle — even though the requester was headless;
//! - a viewer sitting on the AH host with a usable display is served a
//!   `LocalDesktop` window handoff for the SAME request.
//!
//! This runs the real server, the real tenant-scoped `LoginRequestStore`, and
//! the real surface handler over HTTP — nothing about the surface decision is
//! mocked.
//!
//! @tag interactive-login-requests
//! @tag integration
//! @spec specs/Public/Interactive-Login-Requests.md

use std::{path::Path, time::Duration};

use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use reqwest::StatusCode;
use serde_json::json;
use tokio::task::JoinHandle;

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_server(state: AppState) -> anyhow::Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    config.enable_cors = true;

    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;

    Ok(RunningServer { base_url, handle })
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn create_login_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, _abort) = deps.into_state_with_abort_handles();
    start_server(state).await
}

#[tokio::test]
async fn e2e_headless_requester_viewer_gets_remote_view() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = create_login_server(temp.path()).await?;
    let http = reqwest::Client::new();
    let api = format!("{}/api/v1", server.base_url);

    // --- A HEADLESS requester raises a LoginRequest. Note: the create body does
    // NOT carry any surface/display info — the requester's environment is
    // irrelevant to the surface KIND. ---
    let create = http
        .post(format!("{api}/login-requests"))
        .json(&json!({
            "provider": "gemini",
            "profilePath": "/managed/profiles/gemini",
        }))
        .send()
        .await?;
    assert_eq!(create.status(), StatusCode::OK);
    let created: serde_json::Value = create.json().await?;
    let login_id = created["id"].as_str().expect("login id").to_string();

    // The owner is bound to the authenticated principal (the default tenant here)
    // at raise time — not left empty.
    let record: serde_json::Value = http
        .get(format!("{api}/login-requests/{login_id}"))
        .send()
        .await?
        .json()
        .await?;
    assert!(
        record["owner"].as_str().is_some_and(|o| !o.is_empty()),
        "M5: the request owner is bound to the authenticated principal at raise time, got {record}"
    );

    // --- The user opens the Inbox on their own device (a remote browser, NOT on
    // the AH host). The viewer-centric endpoint serves a RemoteView surface with
    // the request-scoped /novnc/ handle — despite the headless requester. ---
    let remote_surface: serde_json::Value = http
        .get(format!("{api}/login-requests/{login_id}/surface"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(
        remote_surface["kind"], "remote_view",
        "a remote/browser viewer is served RemoteView, decided by the viewer not the headless requester"
    );
    let handle = remote_surface["handle"].as_str().expect("remote_view handle");
    assert!(
        handle.starts_with(&format!("/novnc/{login_id}/")),
        "the RemoteView handle is the request-scoped same-origin proxy path, got {handle}"
    );
    assert!(handle.contains(&format!("path=novnc/{login_id}/websockify")));

    // --- The SAME request, opened by a viewer sitting ON the AH host with a
    // usable display, is served a LocalDesktop window handoff (no /novnc/ handle).
    // This proves the KIND is a function of the viewer, not the request. ---
    let local_surface: serde_json::Value = http
        .get(format!(
            "{api}/login-requests/{login_id}/surface?onAhHost=true&hasLocalDisplay=true"
        ))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(
        local_surface["kind"], "local_desktop",
        "an on-host viewer with a display is served LocalDesktop for the same request"
    );
    assert!(
        local_surface.get("handle").is_none() || local_surface["handle"].is_null(),
        "a LocalDesktop surface has no /novnc/ handle (window handoff), got {local_surface}"
    );

    // On the AH host but WITHOUT a display → still RemoteView (no window to hand
    // off), proving the display gate rather than just the host flag.
    let host_no_display: serde_json::Value = http
        .get(format!(
            "{api}/login-requests/{login_id}/surface?onAhHost=true"
        ))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(host_no_display["kind"], "remote_view");

    server.stop().await;
    Ok(())
}
