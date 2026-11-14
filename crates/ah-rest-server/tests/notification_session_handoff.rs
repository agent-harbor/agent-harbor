// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A browser handoff raised by an agent session through the daemon
//! (`specs/Browser-Automation/Browser-Command.md` § "Handing the page to a
//! person", "From inside a sandbox"; `ah_notification_routing::session_handoff`).
//!
//! Inside a sandbox the notification store is hidden, so `ah browser` raises
//! and follows a handoff on the daemon's token-only session listener with the
//! session's capability token, the way these tests call it:
//!
//! - the raise answers a broker key once; the request is person-answered,
//!   names the raising session, is addressed to the `operator` role and
//!   reaches the inbox; the view URL is never sent back to the session;
//! - only a session token of a live session is accepted on these routes
//!   (no credential, a UI token, an SDK token, an ended session's token are
//!   refused), and only a remote view's URL is accepted as the secret;
//! - every call about one handoff needs the broker key and the raising
//!   session: the agent, holding the same session token but not the key,
//!   cannot read the answer, withdraw the request, rewrite its measurements
//!   or answer it; another session does not even see it;
//! - the remote view's press needs the proof of the view URL; with it the
//!   press is recorded as the person's answer and the broker reads it back
//!   with a proof it verifies against its own copy of the URL;
//! - the person's inbox answer (`/respond` with the UI token) reaches the
//!   broker the same way; withdrawing a handoff refuses a late answer.
//!
//! Each test writes its full output to its own log under
//! `target/test-logs/notification-session-handoff/` and prints the path only
//! on failure.

use std::collections::HashMap;
use std::io::Write as _;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_notification_routing::session_handoff::{
    BROKER_KEY_HEADER, RaisedSessionHandoff, SessionHandoffStatus, remote_view_press_proof,
};
use ah_notification_routing::{NotificationState, WEBUI_INBOX_SINK_ID};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_server::data_auth::UiCredentialKind;
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use serde_json::{Value, json};

const VIEW_URL: &str = "http://127.0.0.1:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899";
const ORG: &str = ah_local_db::DEFAULT_TENANT_ID;

struct TestLog {
    path: std::path::PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/notification-session-handoff");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        std::fs::write(&path, format!("test={name}\n")).expect("log");
        Self { path }
    }

    fn line(&self, text: impl std::fmt::Display) {
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&self.path) {
            let _ = writeln!(file, "{text}");
        }
    }

    fn check(&self, ok: bool, what: impl std::fmt::Display) {
        self.line(format!(
            "check {}: {what}",
            if ok { "ok" } else { "FAILED" }
        ));
        if !ok {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            panic!("{what}\nlog={} ({size} bytes)", self.path.display());
        }
    }
}

struct Daemon {
    base: String,
    session_base: String,
    state: ah_rest_server::state::AppState,
    _serve: tokio::task::JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Daemon {
    async fn start() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: temp.path().join("daemon.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            ..ServerConfig::default()
        };
        let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
        let (state, _aborts) = deps.into_state_with_abort_handles();
        assert!(state.notification_routes.is_some(), "store must be wired");
        let cloned = state.clone();
        let server = Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base = format!("http://{}", bound.local_addr());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
        // The listener's root; `call` adds `/api/v1` (`SessionCapabilities`
        // writes `AH_DAEMON_SESSION_URL` with it).
        let session_base = format!("http://{}", listener.local_addr().expect("addr"));
        let bound = bound.with_session_listener(listener);
        let serve = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let http = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !http
            .get(format!("{base}/api/v1/healthz"))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the daemon did not start"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Self {
            base,
            session_base,
            state: cloned,
            _serve: serve,
            _temp: temp,
        }
    }

    /// A live session and its capability token (listing no source).
    async fn session(&self) -> (String, String) {
        let id = self
            .state
            .session_store
            .create_session(&task_request())
            .await
            .expect("session")
            .pop()
            .expect("id");
        let token = self.state.sdk_tokens.mint_session_capability_token(&id, &[]).expect("token");
        (id, token)
    }

    fn store(&self) -> &ah_notification_routing::NotificationStore {
        self.state.notification_routes.as_ref().expect("store")
    }

    async fn row(&self, id: uuid::Uuid) -> ah_notification_routing::Notification {
        self.store().get_notification(ORG, id).await.unwrap().expect("row")
    }
}

fn task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "handoff fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("fixture".to_string()),
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extras: None,
        manager: None,
        labels: HashMap::new(),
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
        allowed_tools: None,
    }
}

fn raise_body(view_url: &str) -> Value {
    json!({
        "instance_id": "b-fixture",
        "profile": "fixture",
        "kind": "captcha",
        "title": "Bot check",
        "body": null,
        "body_format": "text",
        "urgency": "High",
        "expect_response": true,
        "expires_in_secs": 300,
        "visual_handoff_url": view_url,
        "measurements": { "schema_version": 1, "handoff_id": "hra-fixture", "outcome": "pending" }
    })
}

/// A call to the handoff routes on the session listener.
async fn call(
    daemon: &Daemon,
    method: reqwest::Method,
    path: &str,
    authorization: Option<&str>,
    broker_key: Option<&str>,
    body: Option<Value>,
) -> (reqwest::StatusCode, String) {
    let url = format!("{}/api/v1/browser-handoffs{path}", daemon.session_base);
    let mut request = reqwest::Client::new().request(method, &url);
    if let Some(authorization) = authorization {
        request = request.header("authorization", authorization);
    }
    if let Some(key) = broker_key {
        request = request.header(BROKER_KEY_HEADER, key);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.expect("request");
    let status = response.status();
    (status, response.text().await.unwrap_or_default())
}

async fn raise(daemon: &Daemon, token: &str) -> RaisedSessionHandoff {
    let (status, text) = call(
        daemon,
        reqwest::Method::POST,
        "",
        Some(&format!("AhSessionToken {token}")),
        None,
        Some(raise_body(VIEW_URL)),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::CREATED, "raise: {text}");
    serde_json::from_str(&text).expect("raised")
}

#[tokio::test]
async fn a_session_raises_a_person_answered_handoff_and_only_its_broker_follows_it() {
    let log =
        TestLog::new("a_session_raises_a_person_answered_handoff_and_only_its_broker_follows_it");
    let daemon = Daemon::start().await;
    let (session_id, token) = daemon.session().await;
    let auth = format!("AhSessionToken {token}");

    // Who may raise: a live session's token, on the session listener.
    let gui_token = daemon.state.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint");
    let sdk = daemon.state.sdk_tokens.mint_manager_token("task-not-created").expect("sdk");
    for (what, authorization) in [
        ("no credential", None),
        (
            "the person's UI token",
            Some(format!("AhUiToken {gui_token}")),
        ),
        ("an SDK token", Some(format!("AhSdkToken {sdk}"))),
        (
            "a token of no session",
            Some(format!(
                "AhSessionToken {}",
                daemon.state.sdk_tokens.mint_session_capability_token("nobody", &[]).unwrap()
            )),
        ),
    ] {
        for base in [&daemon.session_base, &daemon.base] {
            let response = reqwest::Client::new()
                .post(format!("{base}/api/v1/browser-handoffs"))
                .header("authorization", authorization.clone().unwrap_or_default())
                .json(&raise_body(VIEW_URL))
                .send()
                .await
                .unwrap();
            let status = response.status();
            log.line(format!("raise with {what} at {base}: {status}"));
            log.check(
                status == reqwest::StatusCode::UNAUTHORIZED
                    || status == reqwest::StatusCode::FORBIDDEN,
                format!("raising with {what} must be refused, got {status}"),
            );
        }
    }
    let rows = daemon
        .store()
        .list_notifications(
            ORG,
            &ah_notification_routing::session_handoff::handoff_recipient(ORG),
            &Default::default(),
        )
        .await
        .unwrap();
    log.check(
        rows.is_empty(),
        format!("a refused raise published: {rows:?}"),
    );

    // Only a remote view's URL is the secret.
    for url in [
        "https://phish.example/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899",
        "http://127.0.0.1:45678/login",
    ] {
        let (status, text) = call(
            &daemon,
            reqwest::Method::POST,
            "",
            Some(&auth),
            None,
            Some(raise_body(url)),
        )
        .await;
        log.line(format!("raise with {url}: {status} {text}"));
        log.check(
            status == reqwest::StatusCode::BAD_REQUEST,
            format!("a raise naming {url} must be refused, got {status}"),
        );
    }

    let raised = raise(&daemon, &token).await;
    let id = raised.notification_id;
    log.check(
        raised.broker_key.len() == 64,
        "a 256-bit broker key, in hex",
    );
    let row = daemon.row(id).await;
    log.line(format!("stored: {}", serde_json::to_string(&row).unwrap()));
    log.check(
        ah_notification_routing::requires_person_answer(&row),
        "the request is person-answered",
    );
    log.check(
        row.payload.extras["raised_by_session"] == session_id.as_str()
            && row.payload.extras["visual_handoff_url"] == VIEW_URL
            && row.payload.extras["handoff"]["handoff_id"] == "hra-fixture"
            && !row.to_string_lossy().contains(&raised.broker_key),
        "the request names its session, holds the URL and the measurements, not the key",
    );
    log.check(
        row.recipient == ah_notification_routing::session_handoff::handoff_recipient(ORG),
        "addressed to the operator role",
    );
    let deliveries = daemon.store().list_deliveries(id).await.unwrap();
    log.check(
        deliveries.iter().any(|d| d.sink_id == WEBUI_INBOX_SINK_ID),
        "the request reaches the inbox",
    );

    // The agent: same token, no key (or a wrong one).
    let wrong = "0".repeat(64);
    for key in [None, Some(wrong.as_str())] {
        for (method, path, body) in [
            (reqwest::Method::GET, format!("/{id}"), None),
            (
                reqwest::Method::POST,
                format!("/{id}/end"),
                Some(json!({ "withdraw": true })),
            ),
            (
                reqwest::Method::PUT,
                format!("/{id}/measurements"),
                Some(json!({ "outcome": "done", "completed": true })),
            ),
            (
                reqwest::Method::POST,
                format!("/{id}/remote-view-answer"),
                Some(
                    json!({ "choice": "done", "press_proof": remote_view_press_proof(id, VIEW_URL) }),
                ),
            ),
        ] {
            let (status, text) = call(&daemon, method.clone(), &path, Some(&auth), key, body).await;
            log.line(format!(
                "agent {method} {path} key={key:?}: {status} {text}"
            ));
            log.check(
                status == reqwest::StatusCode::FORBIDDEN,
                format!("the agent's {method} {path} must be refused, got {status}"),
            );
        }
    }
    // Another session does not see it, even with the key.
    let (_, other) = daemon.session().await;
    let (status, _) = call(
        &daemon,
        reqwest::Method::GET,
        &format!("/{id}"),
        Some(&format!("AhSessionToken {other}")),
        Some(&raised.broker_key),
        None,
    )
    .await;
    log.check(
        status == reqwest::StatusCode::NOT_FOUND,
        format!("another session must not see the handoff, got {status}"),
    );
    let row = daemon.row(id).await;
    log.check(
        row.state == NotificationState::AwaitingResponse
            && row.payload.extras["handoff"]["handoff_id"] == "hra-fixture",
        format!("the refused calls changed the request: {:?}", row.state),
    );

    // The broker: status is pending, then a press with a wrong proof is
    // refused, the right one is the person's answer.
    let key = Some(raised.broker_key.as_str());
    let (status, text) = call(
        &daemon,
        reqwest::Method::GET,
        &format!("/{id}"),
        Some(&auth),
        key,
        None,
    )
    .await;
    log.check(
        status.is_success()
            && serde_json::from_str::<SessionHandoffStatus>(&text).ok()
                == Some(SessionHandoffStatus::Pending),
        format!("pending: {status} {text}"),
    );
    let (status, _) = call(
        &daemon,
        reqwest::Method::PUT,
        &format!("/{id}/measurements"),
        Some(&auth),
        key,
        Some(json!({ "handoff_id": "hra-fixture", "outcome": "pending", "taken_over_at": "2026-11-14T00:00:00Z" })),
    )
    .await;
    log.check(
        status == reqwest::StatusCode::NO_CONTENT,
        format!("measurements: {status}"),
    );
    let (status, text) = call(
        &daemon,
        reqwest::Method::POST,
        &format!("/{id}/remote-view-answer"),
        Some(&auth),
        key,
        Some(json!({ "choice": "done", "press_proof": remote_view_press_proof(id, "http://127.0.0.1:1/handoff/x") })),
    )
    .await;
    log.line(format!("wrong press proof: {status} {text}"));
    log.check(
        status == reqwest::StatusCode::FORBIDDEN && !daemon.row(id).await.state.is_terminal(),
        format!("a press without the view's proof must be refused, got {status}"),
    );
    let (status, _) = call(
        &daemon,
        reqwest::Method::POST,
        &format!("/{id}/remote-view-answer"),
        Some(&auth),
        key,
        Some(json!({ "choice": "done", "press_proof": remote_view_press_proof(id, VIEW_URL) })),
    )
    .await;
    log.check(
        status == reqwest::StatusCode::NO_CONTENT,
        format!("the press: {status}"),
    );
    let (status, text) = call(
        &daemon,
        reqwest::Method::GET,
        &format!("/{id}?wait_secs=5"),
        Some(&auth),
        key,
        None,
    )
    .await;
    log.line(format!("answered: {status} {text}"));
    log.check(
        !text.contains("/handoff/"),
        "the status never carries the view URL",
    );
    log.check(!text.contains("broker_key_digest"), "nor the key's digest");
    match serde_json::from_str::<SessionHandoffStatus>(&text) {
        Ok(SessionHandoffStatus::Answered {
            notification,
            response,
            ..
        }) => {
            log.check(
                ah_notification_routing::verify_person_answer(&notification, VIEW_URL).is_ok(),
                "the broker verifies the person's proof against its own copy of the URL",
            );
            log.check(
                notification.payload.extras["person_answer"]["via"] == "remote_view",
                "recorded as the remote view's answer",
            );
            log.check(
                serde_json::to_value(&response).unwrap()["choice_id"] == "done",
                format!("the response: {response:?}"),
            );
        }
        other => log.check(false, format!("expected the answer, got {other:?}")),
    }

    // The broker ends it: the view URL leaves the store; the measurements stay.
    let (status, text) = call(
        &daemon,
        reqwest::Method::POST,
        &format!("/{id}/end"),
        Some(&auth),
        key,
        Some(json!({ "withdraw": true })),
    )
    .await;
    log.check(
        status.is_success() && text.contains("\"withdrawn\":false"),
        format!("an answered handoff is not withdrawn: {status} {text}"),
    );
    let row = daemon.row(id).await;
    log.check(
        row.payload.extras.get("visual_handoff_url").is_none()
            && row.payload.extras["handoff"]["taken_over_at"] == "2026-11-14T00:00:00Z",
        format!(
            "the URL is gone, the measurements kept: {}",
            row.payload.extras
        ),
    );

    // `ah browser handoffs list` inside the session: its own handoffs.
    let (status, text) = call(
        &daemon,
        reqwest::Method::GET,
        "?limit=10",
        Some(&auth),
        None,
        None,
    )
    .await;
    log.line(format!("list: {status} {text}"));
    log.check(
        status.is_success() && text.contains("hra-fixture") && !text.contains("/handoff/"),
        format!("the session lists its handoff: {status} {text}"),
    );
    let (status, text) = call(
        &daemon,
        reqwest::Method::GET,
        "?limit=10",
        Some(&format!("AhSessionToken {other}")),
        None,
        None,
    )
    .await;
    log.check(
        status.is_success() && !text.contains("hra-fixture"),
        format!("another session lists none of it: {status} {text}"),
    );
}

#[tokio::test]
async fn the_persons_inbox_answer_reaches_the_broker_and_a_withdrawal_refuses_a_late_one() {
    let log = TestLog::new(
        "the_persons_inbox_answer_reaches_the_broker_and_a_withdrawal_refuses_a_late_one",
    );
    let daemon = Daemon::start().await;
    let (_, token) = daemon.session().await;
    let auth = format!("AhSessionToken {token}");
    let gui_token = daemon.state.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint");
    let http = reqwest::Client::new();

    // The person answers in the inbox; the broker sees it.
    let first = raise(&daemon, &token).await;
    let respond = |id: uuid::Uuid| format!("{}/api/v1/notifications/{id}/respond", daemon.base);
    let anonymous = http
        .post(respond(first.notification_id))
        .json(&json!({ "kind": "selection", "choice_id": "done" }))
        .send()
        .await
        .unwrap();
    log.check(
        anonymous.status() == reqwest::StatusCode::FORBIDDEN,
        format!(
            "an anonymous inbox answer is refused: {}",
            anonymous.status()
        ),
    );
    let answered = http
        .post(respond(first.notification_id))
        .header("authorization", format!("AhUiToken {gui_token}"))
        .json(&json!({ "kind": "selection", "choice_id": "decline" }))
        .send()
        .await
        .unwrap();
    log.check(
        answered.status().is_success(),
        format!("the person's answer: {}", answered.status()),
    );
    let (status, text) = call(
        &daemon,
        reqwest::Method::GET,
        &format!("/{}?wait_secs=5", first.notification_id),
        Some(&auth),
        Some(&first.broker_key),
        None,
    )
    .await;
    log.line(format!("broker reads: {status} {text}"));
    match serde_json::from_str::<SessionHandoffStatus>(&text) {
        Ok(SessionHandoffStatus::Answered { notification, .. }) => log.check(
            ah_notification_routing::verify_person_answer(&notification, VIEW_URL).is_ok()
                && notification.payload.extras["person_answer"]["via"] == "inbox",
            "the inbox answer carries the person's proof",
        ),
        other => log.check(false, format!("expected the answer, got {other:?}")),
    }

    // The run ends first: the broker withdraws, a late answer is refused.
    let second = raise(&daemon, &token).await;
    let (status, text) = call(
        &daemon,
        reqwest::Method::POST,
        &format!("/{}/end", second.notification_id),
        Some(&auth),
        Some(&second.broker_key),
        Some(json!({ "withdraw": true })),
    )
    .await;
    log.check(
        status.is_success() && text.contains("\"withdrawn\":true"),
        format!("the broker withdraws it: {status} {text}"),
    );
    log.check(
        daemon.row(second.notification_id).await.state == NotificationState::Retracted,
        "the request is withdrawn",
    );
    let late = http
        .post(respond(second.notification_id))
        .header("authorization", format!("AhUiToken {gui_token}"))
        .json(&json!({ "kind": "selection", "choice_id": "done" }))
        .send()
        .await
        .unwrap();
    log.check(
        late.status() == reqwest::StatusCode::CONFLICT,
        format!("a late answer is refused: {}", late.status()),
    );
    let (_, text) = call(
        &daemon,
        reqwest::Method::GET,
        &format!("/{}", second.notification_id),
        Some(&auth),
        Some(&second.broker_key),
        None,
    )
    .await;
    log.check(
        matches!(
            serde_json::from_str::<SessionHandoffStatus>(&text),
            Ok(SessionHandoffStatus::Cancelled { .. })
        ),
        format!("the broker reads it cancelled: {text}"),
    );

    // An ended session's token is refused.
    let (session_id, ended_token) = daemon.session().await;
    let mut internal = daemon
        .state
        .session_store
        .get_session(&session_id)
        .await
        .unwrap()
        .expect("session");
    internal.session.status = SessionStatus::Completed;
    daemon.state.session_store.update_session(&session_id, &internal).await.unwrap();
    let (status, _) = call(
        &daemon,
        reqwest::Method::POST,
        "",
        Some(&format!("AhSessionToken {ended_token}")),
        None,
        Some(raise_body(VIEW_URL)),
    )
    .await;
    log.check(
        status == reqwest::StatusCode::UNAUTHORIZED,
        format!("an ended session cannot raise: {status}"),
    );
}

/// What the daemon serves anybody else about a session-raised handoff: the
/// view URL and the broker key's digest are not in it.
#[tokio::test]
async fn the_notification_reads_hide_the_brokers_secrets() {
    let log = TestLog::new("the_notification_reads_hide_the_brokers_secrets");
    let daemon = Daemon::start().await;
    let (_, token) = daemon.session().await;
    let raised = raise(&daemon, &token).await;
    let anonymous = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/notifications/{}",
            daemon.base, raised.notification_id
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    log.line(format!("anonymous read: {anonymous}"));
    log.check(
        !anonymous.contains("/handoff/") && !anonymous.contains("broker_key_digest"),
        "an anonymous read carries neither the view URL nor the key's digest",
    );
}

/// A session's listing finds its own handoffs however many newer handoffs
/// other sessions raised: the `limit` counts this session's handoffs, not
/// the rows read before the session filter (regression: the store's row limit
/// was the listing's limit, so another session's newer handoffs crowded a
/// session's own out of `ah browser handoffs list`).
#[tokio::test]
async fn a_sessions_listing_is_not_crowded_out_by_other_sessions() {
    let log = TestLog::new("a_sessions_listing_is_not_crowded_out_by_other_sessions");
    let daemon = Daemon::start().await;
    let (_, mine) = daemon.session().await;
    let (_, other) = daemon.session().await;
    let own = raise(&daemon, &mine).await;
    for _ in 0..3 {
        raise(&daemon, &other).await;
    }
    for limit in [1, 2] {
        let (status, text) = call(
            &daemon,
            reqwest::Method::GET,
            &format!("?limit={limit}"),
            Some(&format!("AhSessionToken {mine}")),
            None,
            None,
        )
        .await;
        log.line(format!("list limit={limit}: {status} {text}"));
        let listed = serde_json::from_str::<Value>(&text).unwrap_or_default()["handoffs"]
            .as_array()
            .map(Vec::len);
        log.check(
            status.is_success() && listed == Some(1),
            format!(
                "the session's one handoff ({}) must be listed with limit={limit}, got {status} {text}",
                own.notification_id
            ),
        );
    }
    let (status, text) = call(
        &daemon,
        reqwest::Method::GET,
        "?limit=2",
        Some(&format!("AhSessionToken {other}")),
        None,
        None,
    )
    .await;
    let listed = serde_json::from_str::<Value>(&text).unwrap_or_default()["handoffs"]
        .as_array()
        .map(Vec::len);
    log.check(
        status.is_success() && listed == Some(2),
        format!("the limit still bounds a listing: {status} {text}"),
    );
}

/// `Notification` does not implement `Display`; a lossy JSON rendering for
/// the "never stored" checks.
trait Lossy {
    fn to_string_lossy(&self) -> String;
}

impl Lossy for ah_notification_routing::Notification {
    fn to_string_lossy(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}
