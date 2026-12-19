// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A server that launches sessions serves them a session listener of its
//! own, and tells each session it launches where it is (SDS5;
//! `ah_rest_server::data_auth`).
//!
//! The session listener is the only daemon port a sandboxed session may
//! reach, and a sandboxed launch with no browser network reports that
//! narrowing through it (`POST /api/v1/browser-network`) before its agent
//! starts (`specs/Browser-Automation/Browser-Command.md`); a launch given a
//! token but no listener refuses to start its agent
//! (`crates/ah-cli/tests/agent_start_session_token_without_listener_linux.rs`).
//! `ah daemon` and `ah acp` bind a listener themselves, and every other
//! server (the standalone `ah-rest-server`, the e2e harnesses) is built as
//! this test builds one: `DefaultServerDependencies::new`,
//! `Server::with_state(..).bind()`, and no
//! `BoundServer::with_session_listener`. Before the server bound one itself,
//! such a server launched each session with its token and no
//! `AH_DAEMON_SESSION_URL`, so a sandboxed leaf never started.
//!
//! The path driven is the production one: `POST /api/v1/tasks` to the main
//! port, the real executor launching the session with the environment it
//! mints, and requests to the listener that environment names, through its
//! real token-only gate. Mocked: the `ah` launcher the executor spawns, a
//! stand-in named through `AH_BIN` (the production seam, as in
//! `task_create_extensions_consume.rs`) that records the environment it was
//! launched with and stays running until the test releases it. The claim is
//! the server's half (what it hands the launcher, and what it serves at the
//! address it handed); the launcher's half runs in the `ah-cli` test above.
//!
//! The full output goes to a log under `target/test-logs/` whose path is
//! printed only when the test fails.

#![cfg(unix)]

#[path = "common/failure_log.rs"]
mod failure_log;

use std::path::Path;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::data_auth::{SESSION_TOKEN_ENV, SESSION_URL_ENV, UiCredentialKind};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};

/// The stand-in for the `ah` the executor spawns (`AH_BIN`). A launch that
/// carries a session token is the session's: it records its arguments, the
/// token and the listener URL it was given, then stays running (so the
/// session stays live for its token) until `$RELEASE` exists, for at most
/// two minutes. Any other `ah` the executor runs records itself and exits 0.
const STAND_IN_AH: &str = r#"#!/usr/bin/env python3
import json, os, sys, time
with open(os.environ["SBL_STAND_IN_AH_LOG"], "a") as f:
    f.write(json.dumps({
        "argv": sys.argv[1:],
        "token": os.environ.get("AH_SESSION_TOKEN"),
        "url": os.environ.get("AH_DAEMON_SESSION_URL"),
    }) + "\n")
if os.environ.get("AH_SESSION_TOKEN"):
    deadline = time.time() + 120
    while time.time() < deadline and not os.path.exists(os.environ["SBL_STAND_IN_AH_RELEASE"]):
        time.sleep(0.1)
"#;

fn task_request(workspace: &Path) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "the session listener".into(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        // No sandbox named: the launcher runs it under its default profile,
        // `local`, as `manager_full_loop_e2e`'s leaves run.
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("sonnet".into()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: std::collections::HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// Releases the stand-in launcher when the test ends, however it ends.
struct Release(std::path::PathBuf);

impl Drop for Release {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.0, b"");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_bound_without_a_session_listener_serves_its_own_to_its_sessions() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut log = failure_log::FailureLog::new(
        "server_binds_its_session_listener",
        "a_server_bound_without_a_session_listener_serves_its_own_to_its_sessions",
    );
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let stand_in = tmp.path().join("ah");
    std::fs::write(&stand_in, STAND_IN_AH).expect("stand-in ah");
    std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let launches = tmp.path().join("launches.jsonl");
    let release = Release(tmp.path().join("release"));
    // SAFETY: set before the server or any other thread reads the
    // environment; nextest runs each test in its own process.
    unsafe {
        std::env::set_var("AH_HOME", tmp.path().join("home"));
        std::env::set_var("AH_BIN", &stand_in);
        std::env::set_var("SBL_STAND_IN_AH_LOG", &launches);
        std::env::set_var("SBL_STAND_IN_AH_RELEASE", &release.0);
        std::env::remove_var(SESSION_TOKEN_ENV);
        std::env::remove_var(SESSION_URL_ENV);
    }

    // The configuration names no session listener, as the standalone server's
    // and the e2e harnesses' do.
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: tmp.path().join("rest.sqlite").to_string_lossy().into_owned(),
        recordings_dir: Some(tmp.path().join("recordings")),
        ..ServerConfig::default()
    };
    assert_eq!(config.session_listener_addr, None);
    let deps = DefaultServerDependencies::new(config.clone()).await.expect("dependencies");
    let (state, aborts) = deps.into_state_with_abort_handles();
    let ui_auth = state.ui_auth.clone();
    let narrowed = state.direct_sessions.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let http = reqwest::Client::builder().no_proxy().build().expect("client");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !http
        .get(format!("{base}/api/v1/healthz"))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server never became healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // A task through the main port; the executor launches its session.
    let response = http
        .post(format!("{base}/api/v1/tasks"))
        .json(&task_request(&workspace))
        .send()
        .await
        .expect("create the task");
    let status = response.status();
    let body: serde_json::Value = response.json().await.unwrap_or_default();
    log.record(format_args!("POST /api/v1/tasks -> {status} {body}"));
    assert!(status.is_success(), "the task is created: {status} {body}");
    let session_id = body["session_ids"][0]
        .as_str()
        .unwrap_or_else(|| panic!("the task names its session: {body}"))
        .to_string();

    // The launch the executor made: the stand-in records it.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let launch = loop {
        let text = std::fs::read_to_string(&launches).unwrap_or_default();
        let found = text
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|line| line["token"].is_string());
        if let Some(found) = found {
            break found;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the executor never launched the session with its token; launches: {text}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    log.record(format_args!(
        "the launch's arguments: {} (url {})",
        launch["argv"], launch["url"]
    ));
    let token = launch["token"].as_str().expect("the token").to_string();
    let url = launch["url"].as_str().unwrap_or_else(|| {
        panic!(
            "the session was launched with its token but no {SESSION_URL_ENV}: the server \
             serves it no session listener"
        )
    });
    let listener = ah_rest_server::data_auth::session_listener_root(url).expect("a listener URL");
    let listener = listener.trim_end_matches('/').to_string();
    log.record(format_args!("the session listener: {listener}"));
    assert!(
        listener.starts_with("http://127.0.0.1:"),
        "the session listener is on loopback: {listener}"
    );
    assert_ne!(
        listener, base,
        "the session listener is not the main REST port"
    );

    // The listener the session was told is served, behind the token-only
    // gate: the session's token narrows its browser network there.
    let response = http
        .post(format!("{listener}/api/v1/browser-network"))
        .header("authorization", format!("AhSessionToken {token}"))
        .json(&serde_json::json!({ "network": "none" }))
        .send()
        .await
        .expect("the session listener answers");
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    log.record(format_args!("narrowing with the token -> {status} {text}"));
    assert!(
        status.is_success(),
        "the session's token narrows its browser network on the listener: {status} {text}"
    );
    assert!(
        narrowed.narrowed_networks().is_narrowed(&session_id),
        "the server recorded the session's narrowed browser network"
    );

    // A credential that is not a session's (the person's UI token), and none.
    let gui_token = ui_auth.mint(UiCredentialKind::GuiToken).expect("a UI token");
    for (label, authorization) in [
        ("a UI token", Some(format!("Bearer {gui_token}"))),
        ("no credential", None),
    ] {
        let mut request = http
            .post(format!("{listener}/api/v1/browser-network"))
            .json(&serde_json::json!({ "network": "none" }));
        if let Some(authorization) = authorization {
            request = request.header("authorization", authorization);
        }
        let response = request.send().await.expect("the session listener answers");
        let status = response.status();
        log.record(format_args!("{label} -> {status}"));
        assert_eq!(
            status,
            reqwest::StatusCode::UNAUTHORIZED,
            "the session listener refuses {label}"
        );
    }

    drop(release);
    serving.abort();
    for abort in aborts {
        abort.abort();
    }
}
