// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential-Automation **M13/M17**: `GET /api/v1/login-requests/{id}/enrollment`,
//! the metadata-only status of a login request's hard-credential enrollment
//! that the WebUI's enrollment step polls
//! (`specs/Hard-Credential-Enrollment-and-Transfer.md` § 1.5.2).
//!
//! The real server, the real tenant-scoped login-request store and the real
//! handler run over HTTP. The `ah credentials enroll` command is not run here
//! (it needs a browser and a vault; `crates/ah-cli/tests/
//! credential_enrollment_m17.rs` runs it for real and polls this same route):
//! the tests advance the progress record with the library call the command
//! itself makes, which is the boundary this route reads.
//!
//! Every identity here is invented; a progress record never carries a
//! credential, and the response is asserted to stay that way.

use std::time::Duration;

use ah_credentials::enrollment_progress::{
    EnrollmentFactorKind, EnrollmentProgress, load_progress, persist_progress,
};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// The registry directory is process-global (an environment variable), so the
/// tests of this binary take turns.
static REGISTRY_ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

async fn start_server(temp: &std::path::Path) -> anyhow::Result<RunningServer> {
    // The server records and reads sidecars in the login-surface registry
    // directory; the tests of this binary take turns on the variable.
    std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", temp.join("login-surfaces"));
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, _abort): (AppState, _) = deps.into_state_with_abort_handles();
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    let http = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while http
        .get(format!("{base_url}/api/v1/healthz"))
        .send()
        .await
        .map(|r| !r.status().is_success())
        .unwrap_or(true)
    {
        assert!(tokio::time::Instant::now() < deadline, "server not healthy");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(RunningServer { base_url, handle })
}

async fn create(http: &reqwest::Client, api: &str, body: Value) -> String {
    let created: Value = http
        .post(format!("{api}/login-requests"))
        .json(&body)
        .send()
        .await
        .expect("create")
        .error_for_status()
        .expect("created")
        .json()
        .await
        .expect("json");
    created["id"].as_str().expect("id").to_string()
}

async fn enrollment(http: &reqwest::Client, api: &str, id: &str) -> (StatusCode, Value) {
    let response = http
        .get(format!("{api}/login-requests/{id}/enrollment"))
        .send()
        .await
        .expect("get enrollment");
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

fn factors(body: &Value) -> Vec<(String, String)> {
    body["factors"]
        .as_array()
        .expect("factors")
        .iter()
        .map(|f| {
            (
                f["factor"].as_str().unwrap().to_string(),
                f["status"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enrollment_status_follows_the_progress_of_the_enroll_command() -> anyhow::Result<()> {
    let _turn = REGISTRY_ENV.lock().await;
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = reqwest::Client::new();
    let api = format!("{}/api/v1", server.base_url);
    let dir = temp.path().join("login-surfaces");

    // A plain session-only login records no enrollment.
    let plain = create(
        &http,
        &api,
        json!({ "provider": "claude", "profilePath": "/profiles.example.test/claude-plain" }),
    )
    .await;
    let (status, body) = enrollment(&http, &api, &plain).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "none", "{body}");
    assert_eq!(body["factors"], json!([]), "{body}");
    assert!(body.get("command").is_none(), "{body}");

    // A request for passkey + TOTP + a minted token is all pending, in run
    // order, and names the command.
    let id = create(
        &http,
        &api,
        json!({
            "provider": "claude",
            "profilePath": "/profiles.example.test/claude-work",
            "purpose": "mint_issued_token",
            "autonomy": "stored_factors",
            "enroll": ["passkey", "totp"],
        }),
    )
    .await;
    let (_, body) = enrollment(&http, &api, &id).await;
    assert_eq!(body["state"], "pending", "{body}");
    assert_eq!(body["provider"], "claude");
    assert_eq!(
        factors(&body),
        vec![
            ("passkey".to_string(), "pending".to_string()),
            ("totp".to_string(), "pending".to_string()),
            ("setup_token".to_string(), "pending".to_string()),
        ]
    );
    assert_eq!(
        body["command"],
        format!("ah credentials enroll --request {id}")
    );

    // The command establishes the passkey and fails on the TOTP step.
    let mut progress = load_progress(&dir, &id)?.expect("the create recorded a progress record");
    progress.mark_established(EnrollmentFactorKind::Passkey);
    progress.mark_failed(EnrollmentFactorKind::Totp);
    persist_progress(&dir, &progress)?;
    let (_, body) = enrollment(&http, &api, &id).await;
    assert_eq!(body["state"], "pending", "{body}");
    assert_eq!(
        factors(&body),
        vec![
            ("passkey".to_string(), "established".to_string()),
            ("totp".to_string(), "failed".to_string()),
            ("setup_token".to_string(), "pending".to_string()),
        ]
    );

    // A retry establishes the rest: complete, and no command is offered.
    progress.mark_established(EnrollmentFactorKind::Totp);
    progress.mark_established(EnrollmentFactorKind::SetupToken);
    persist_progress(&dir, &progress)?;
    let (_, body) = enrollment(&http, &api, &id).await;
    assert_eq!(body["state"], "complete", "{body}");
    assert!(body.get("command").is_none(), "{body}");
    assert!(factors(&body).iter().all(|(_, s)| s == "established"));

    // The response carries kinds and states only.
    let text = body.to_string();
    for forbidden in ["secret", "seed", "otpauth", "password", "cookie", "sk-ant"] {
        assert!(!text.contains(forbidden), "{forbidden} in {text}");
    }

    server.handle.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enrollment_status_is_scoped_to_the_owner_and_to_known_requests() -> anyhow::Result<()> {
    let _turn = REGISTRY_ENV.lock().await;
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = reqwest::Client::new();
    let api = format!("{}/api/v1", server.base_url);
    let dir = temp.path().join("login-surfaces");

    let id = create(
        &http,
        &api,
        json!({
            "provider": "chatgpt",
            "profilePath": "/profiles.example.test/chatgpt-main",
            "purpose": "persistent_account",
            "autonomy": "stored_factors",
            "enroll": ["totp"],
        }),
    )
    .await;
    // A record naming another tenant as owner is not served to this one.
    let mut other: EnrollmentProgress =
        load_progress(&dir, &id)?.expect("the create recorded a progress record");
    assert!(!other.owner.is_empty(), "the owner is bound at raise time");
    other.owner = "another-tenant".to_string();
    persist_progress(&dir, &other)?;
    let (status, body) = enrollment(&http, &api, &id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "none", "{body}");
    assert_eq!(body["factors"], json!([]), "{body}");

    // An unknown request id is a 404 and a malformed one a 400, never "none".
    let unknown = "999999";
    assert_eq!(
        enrollment(&http, &api, unknown).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        enrollment(&http, &api, "not-a-number").await.0,
        StatusCode::BAD_REQUEST
    );

    server.handle.abort();
    Ok(())
}
