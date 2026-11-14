// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's browser through the daemon, and the person's live page
//! (`specs/Browser-Automation/Browser-Command.md` § "Handing the page to a
//! person", "From inside a sandbox"; `ah_rest_server::browser_hosts`,
//! `ah_rest_server::handoff_view_proxy`).
//!
//! - **No raise.** A session cannot raise a handoff, with a view URL of its
//!   own or any other: `POST /api/v1/browser-handoffs` is not a route, so
//!   nothing reaches the person's inbox from a session's own request
//!   (`issues/2026-11-14-a-session-can-raise-a-handoff-whose-view-is-its-own-loopback-server.org`).
//!   The handoffs the daemon's browser host raises for a session are listed
//!   to that session, and only to it.
//! - **Profiles.** A session drives a browser profile only when the
//!   configuration offers `browser-profile:<name>` to agents and the
//!   session's launch granted it; anything else is `403` and the host is not
//!   asked. A run whose session goes away is cancelled.
//! - **The person's live page.** The daemon serves a handoff's remote view
//!   behind the person's UI credential: no credential, a session's token or
//!   the WebUI cookie on a cross-site request is refused, a foreign `Host` or
//!   `Origin` is refused, the view's token never reaches the person's
//!   browser, and the view's own page policy and WebSocket go through intact.
//!   The view here is a stand-in that applies the Electron host's own checks
//!   (`remote-view.ts`: its `Host`, its token, no foreign `Origin`), so a
//!   proxy that forwarded the person's `Host` or `Origin` would be refused by
//!   it as the real one refuses.
//!
//! Each test writes its full output to its own log under
//! `target/test-logs/notification-session-handoff/` and prints the path only
//! on failure.

use std::collections::HashMap;
use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_notification_routing::session_handoff::{RAISED_BY_SESSION_EXTRAS_KEY, handoff_recipient};
use ah_notification_routing::{
    AttentionKind, BasicNotificationRouter, ContentFormat, NotificationRouter as _,
    RequestHumanAttentionOpts, SinkRegistry, Urgency, WebUiInboxSink, build_new_notification,
};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::browser_hosts::{
    BrowserHostCaller, BrowserHostError, BrowserInstanceRequest, BrowserRunRequest,
    SessionBrowserHosts,
};
use ah_rest_server::data_auth::UiCredentialKind;
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

const ORG: &str = ah_local_db::DEFAULT_TENANT_ID;
/// The profile the test configuration offers to agents.
const GRANTED: &str = "acme";
/// A profile a session's token may list but the configuration does not offer.
const UNOFFERED: &str = "unoffered";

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

/// What the stand-in browser host saw.
#[derive(Default)]
struct HostCalls {
    runs: Vec<(String, String)>,
    instances: Vec<(String, String)>,
    cancelled: usize,
}

/// A stand-in for `ah daemon`'s browser hosts: answers at once, or, for a
/// script that is `wait`, until the run is cancelled.
#[derive(Clone, Default)]
struct FakeHosts {
    calls: Arc<Mutex<HostCalls>>,
}

#[async_trait::async_trait]
impl SessionBrowserHosts for FakeHosts {
    async fn run(
        &self,
        caller: &BrowserHostCaller,
        request: BrowserRunRequest,
        cancel: CancellationToken,
    ) -> Result<Value, BrowserHostError> {
        self.calls
            .lock()
            .unwrap()
            .runs
            .push((caller.session_id.clone(), request.profile.clone()));
        if request.script == "wait" {
            cancel.cancelled().await;
            self.calls.lock().unwrap().cancelled += 1;
            return Err(BrowserHostError::Failed("cancelled".into()));
        }
        Ok(json!({
            "instance_id": "b-fake",
            "instance_created": true,
            "warnings": [],
            "execution": { "result": { "profile": request.profile }, "artifacts": [], "events": [], "error": null },
        }))
    }

    async fn create_instance(
        &self,
        caller: &BrowserHostCaller,
        request: BrowserInstanceRequest,
    ) -> Result<Value, BrowserHostError> {
        self.calls
            .lock()
            .unwrap()
            .instances
            .push((caller.session_id.clone(), request.profile.clone()));
        Ok(json!({ "id": "b-fake", "profile": request.profile }))
    }

    async fn list_instances(&self, _caller: &BrowserHostCaller) -> Result<Value, BrowserHostError> {
        Ok(json!({ "instances": [] }))
    }

    async fn kill_instance(
        &self,
        caller: &BrowserHostCaller,
        profile: &str,
    ) -> Result<Value, BrowserHostError> {
        self.calls
            .lock()
            .unwrap()
            .instances
            .push((caller.session_id.clone(), format!("kill:{profile}")));
        Ok(json!({ "killed": [profile] }))
    }
}

struct Daemon {
    base: String,
    main_authority: String,
    session_base: String,
    state: ah_rest_server::state::AppState,
    hosts: FakeHosts,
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
        let (mut state, _aborts) = deps.into_state_with_abort_handles();
        assert!(state.notification_routes.is_some(), "store must be wired");
        // The user's configuration offers one profile to agents.
        let user = json!({ "data-sources": { format!("browser-profile:{GRANTED}"): { "agent-access": "granted" } } });
        let policy = ah_config_types::data_sources::DataAccessPolicy::from_layers([(
            "user",
            ah_config_types::policy_floor::ConfigScopeTier::Configured,
            &user,
        )])
        .expect("policy");
        state.data_access = Arc::new(ah_rest_server::data_access::DataAccess::with_policy(policy));
        let hosts = FakeHosts::default();
        state.browser_hosts = Some(Arc::new(hosts.clone()));
        let cloned = state.clone();
        let server = Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let main_authority = bound.local_addr().to_string();
        let base = format!("http://{main_authority}");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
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
            main_authority,
            session_base,
            state: cloned,
            hosts,
            _serve: serve,
            _temp: temp,
        }
    }

    /// A live session and its capability token listing `sources`.
    async fn session(&self, sources: &[&str]) -> (String, String) {
        let id = self
            .state
            .session_store
            .create_session(&task_request())
            .await
            .expect("session")
            .pop()
            .expect("id");
        let sources: Vec<String> = sources.iter().map(|s| s.to_string()).collect();
        let token = self
            .state
            .sdk_tokens
            .mint_session_capability_token(&id, &sources)
            .expect("token");
        (id, token)
    }

    fn gui_token(&self) -> String {
        self.state.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint")
    }

    async fn webui_cookie(&self) -> String {
        let code = self.state.ui_auth.mint(UiCredentialKind::LoginCode).expect("code");
        let secret = self
            .state
            .ui_auth
            .exchange_login_code(&code)
            .await
            .expect("exchange")
            .expect("a WebUI session")
            .0;
        format!("ah_ui_session={secret}")
    }

    fn store(&self) -> Arc<ah_notification_routing::NotificationStore> {
        self.state.notification_routes.clone().expect("store")
    }

    /// Raise a handoff as the daemon's browser host does: person-answered,
    /// for `session`, with `view_url` (the host's own remote view).
    async fn raise_as_host(&self, session: &str, view_url: &str) -> uuid::Uuid {
        let store = self.store();
        let registry = SinkRegistry::new();
        registry.register(Arc::new(WebUiInboxSink::new(store.clone())));
        let router = BasicNotificationRouter::new(store, registry, ORG.to_string());
        let opts = RequestHumanAttentionOpts {
            session_id: "b-fixture".to_string(),
            script: "ah browser run-script (profile acme)".to_string(),
            kind: AttentionKind::Captcha,
            title: "Bot check".to_string(),
            body: None,
            body_format: ContentFormat::Text,
            urgency: Urgency::High,
            expect_response: true,
            response_schema: None,
            expires_in_secs: Some(600),
            visual_handoff_url: Some(view_url.to_string()),
            answer_by_person: true,
        };
        let mut body = build_new_notification(&handoff_recipient(ORG), &opts);
        body.expect_response = true;
        let extras = body.payload.extras.as_object_mut().expect("extras");
        extras.insert(RAISED_BY_SESSION_EXTRAS_KEY.to_string(), json!(session));
        extras.insert(
            "handoff".to_string(),
            json!({ "schema_version": 1, "handoff_id": format!("hra-{session}"), "profile": GRANTED, "outcome": "pending" }),
        );
        router.publish(body).await.expect("publish").id
    }

    async fn handoff_rows(&self) -> usize {
        self.store()
            .list_notifications(
                ORG,
                &handoff_recipient(ORG),
                &ah_notification_routing::ListNotificationsFilters::default(),
            )
            .await
            .expect("list")
            .len()
    }
}

/// A request on the session listener (`main`: false) or the main port.
async fn call(
    daemon: &Daemon,
    main: bool,
    method: reqwest::Method,
    path: &str,
    authorization: Option<&str>,
    body: Option<Value>,
) -> (reqwest::StatusCode, String) {
    let base = if main {
        &daemon.base
    } else {
        &daemon.session_base
    };
    let mut request = reqwest::Client::new().request(method, format!("{base}{path}"));
    if let Some(authorization) = authorization {
        request = request.header("authorization", authorization);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.expect("request");
    let status = response.status();
    (status, response.text().await.unwrap_or_default())
}

fn bearer(token: &str) -> String {
    format!("AhSessionToken {token}")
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

/// The body the retired raise route took, naming a page the session serves.
fn raise_body(view_url: &str) -> Value {
    json!({
        "instance_id": "b-fixture",
        "profile": GRANTED,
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

/// R1: whatever URL it names, a session's raise reaches nothing. The URL is
/// one the session could serve itself (a loopback port and a token of the
/// remote view's shape), and the session holds the profile's grant: before,
/// the daemon accepted exactly this (`201`) and published it to the person.
#[tokio::test]
async fn a_session_cannot_raise_a_handoff_with_its_own_view_url() {
    let log = TestLog::new("a_session_cannot_raise_a_handoff_with_its_own_view_url");
    let daemon = Daemon::start().await;
    let (_, token) = daemon.session(&[&format!("browser-profile:{GRANTED}")]).await;
    // A page the agent itself listens on.
    let own = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("own listener");
    let own_url = format!(
        "http://127.0.0.1:{}/handoff/{}",
        own.local_addr().unwrap().port(),
        "ab".repeat(32)
    );
    for main in [false, true] {
        let (status, text) = call(
            &daemon,
            main,
            reqwest::Method::POST,
            "/api/v1/browser-handoffs",
            Some(&bearer(&token)),
            Some(raise_body(&own_url)),
        )
        .await;
        log.line(format!("raise main={main}: {status} {text}"));
        log.check(
            status == reqwest::StatusCode::METHOD_NOT_ALLOWED,
            format!("a raise is not a route (main port: {main}), got {status}"),
        );
        // Nor are the per-handoff calls of the retired protocol.
        for path in [
            "/api/v1/browser-handoffs/00000000-0000-0000-0000-000000000001/remote-view-answer",
            "/api/v1/browser-handoffs/00000000-0000-0000-0000-000000000001/end",
        ] {
            let (status, _) = call(
                &daemon,
                main,
                reqwest::Method::POST,
                path,
                Some(&bearer(&token)),
                Some(json!({})),
            )
            .await;
            log.check(
                status == reqwest::StatusCode::NOT_FOUND,
                format!("{path} is not a route, got {status}"),
            );
        }
    }
    log.check(
        daemon.handoff_rows().await == 0,
        "nothing reached the person's inbox from the session",
    );
    // The session's browser run carries no view URL of its own either.
    let (status, text) = call(
        &daemon,
        false,
        reqwest::Method::POST,
        "/api/v1/browser-runs",
        Some(&bearer(&token)),
        Some(json!({ "profile": GRANTED, "script": "return 1", "timeout_ms": 5000, "visual_handoff_url": own_url })),
    )
    .await;
    log.line(format!("run with a view URL: {status} {text}"));
    log.check(
        status.is_client_error() && daemon.hosts.calls.lock().unwrap().runs.is_empty(),
        format!("a run naming a view URL is refused before the host, got {status}"),
    );
}

/// The handoffs the daemon's browser host raised for a session are listed
/// to that session only, and its listing is not crowded out by other
/// sessions' newer handoffs (the row limit counts the session's own).
#[tokio::test]
async fn a_session_lists_only_the_handoffs_raised_for_it() {
    let log = TestLog::new("a_session_lists_only_the_handoffs_raised_for_it");
    let daemon = Daemon::start().await;
    let (mine_id, mine) = daemon.session(&[]).await;
    let (other_id, other) = daemon.session(&[]).await;
    let view = format!("http://127.0.0.1:45678/handoff/{}", "cd".repeat(32));
    daemon.raise_as_host(&mine_id, &view).await;
    for _ in 0..3 {
        daemon.raise_as_host(&other_id, &view).await;
    }
    for (token, limit, expected) in [(&mine, 1, 1), (&mine, 2, 1), (&other, 2, 2)] {
        let (status, text) = call(
            &daemon,
            false,
            reqwest::Method::GET,
            &format!("/api/v1/browser-handoffs?limit={limit}"),
            Some(&bearer(token)),
            None,
        )
        .await;
        log.line(format!("list limit={limit}: {status} {text}"));
        let listed = serde_json::from_str::<Value>(&text).unwrap_or_default()["handoffs"]
            .as_array()
            .map(Vec::len);
        log.check(
            status.is_success() && listed == Some(expected),
            format!("listing with limit={limit}: expected {expected}, got {status} {text}"),
        );
        log.check(
            !text.contains("/handoff/"),
            "a listing never carries a view URL",
        );
    }
    // Only a session's token lists: the person's credential has the inbox.
    let (status, _) = call(
        &daemon,
        true,
        reqwest::Method::GET,
        "/api/v1/browser-handoffs",
        Some(&format!("AhUiToken {}", daemon.gui_token())),
        None,
    )
    .await;
    log.check(
        status == reqwest::StatusCode::UNAUTHORIZED,
        format!("a UI token lists nothing: {status}"),
    );
}

/// A session drives a profile only when the configuration offers it and the
/// session's launch granted it; the host is never asked otherwise. Listing
/// names no profile and needs only the session's token.
#[tokio::test]
async fn a_session_drives_only_the_browser_profiles_it_is_granted() {
    let log = TestLog::new("a_session_drives_only_the_browser_profiles_it_is_granted");
    let daemon = Daemon::start().await;
    let (_, ungranted) = daemon.session(&[]).await;
    let (granted_id, granted) = daemon
        .session(&[
            &format!("browser-profile:{GRANTED}"),
            &format!("browser-profile:{UNOFFERED}"),
        ])
        .await;
    let run =
        |profile: &str| json!({ "profile": profile, "script": "return 1", "timeout_ms": 5000 });
    let instance = |profile: &str| json!({ "profile": profile });
    let gui = format!("AhUiToken {}", daemon.gui_token());
    for (authorization, profile, expected) in [
        (
            Some(bearer(&ungranted)),
            GRANTED,
            reqwest::StatusCode::FORBIDDEN,
        ),
        (
            Some(bearer(&granted)),
            UNOFFERED,
            reqwest::StatusCode::FORBIDDEN,
        ),
        (
            Some(bearer(&granted)),
            "other",
            reqwest::StatusCode::FORBIDDEN,
        ),
        (
            Some(gui.clone()),
            GRANTED,
            reqwest::StatusCode::UNAUTHORIZED,
        ),
        (None, GRANTED, reqwest::StatusCode::UNAUTHORIZED),
    ] {
        for (path, body, method) in [
            ("/api/v1/browser-runs", run(profile), reqwest::Method::POST),
            (
                "/api/v1/browser-instances",
                instance(profile),
                reqwest::Method::POST,
            ),
        ] {
            let (status, text) = call(
                &daemon,
                false,
                method,
                path,
                authorization.as_deref(),
                Some(body),
            )
            .await;
            log.line(format!("{path} {profile}: {status} {text}"));
            log.check(
                status == expected,
                format!("{path} for {profile}: expected {expected}, got {status}"),
            );
        }
        let (status, _) = call(
            &daemon,
            false,
            reqwest::Method::DELETE,
            &format!("/api/v1/browser-instances/{profile}"),
            authorization.as_deref(),
            None,
        )
        .await;
        log.check(
            status == expected,
            format!("kill {profile}: expected {expected}, got {status}"),
        );
    }
    {
        let calls = daemon.hosts.calls.lock().unwrap();
        log.check(
            calls.runs.is_empty() && calls.instances.is_empty(),
            "no refused call reached the host",
        );
    }

    // Granted and offered: the run streams the host's outcome.
    let (status, text) = call(
        &daemon,
        false,
        reqwest::Method::POST,
        "/api/v1/browser-runs",
        Some(&bearer(&granted)),
        Some(run(GRANTED)),
    )
    .await;
    log.line(format!("granted run: {status} {text}"));
    let outcome = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|line| line.get("result").is_some());
    log.check(
        status.is_success()
            && outcome.is_some_and(|o| o["result"]["execution"]["result"]["profile"] == GRANTED),
        format!("the granted run answers the host's outcome: {status} {text}"),
    );
    let (status, _) = call(
        &daemon,
        false,
        reqwest::Method::POST,
        "/api/v1/browser-instances",
        Some(&bearer(&granted)),
        Some(instance(GRANTED)),
    )
    .await;
    log.check(
        status == reqwest::StatusCode::CREATED,
        format!("granted instance: {status}"),
    );
    let (status, _) = call(
        &daemon,
        false,
        reqwest::Method::GET,
        "/api/v1/browser-instances",
        Some(&bearer(&ungranted)),
        None,
    )
    .await;
    log.check(
        status.is_success(),
        format!("any session lists its own instances: {status}"),
    );
    let calls = daemon.hosts.calls.lock().unwrap();
    log.check(
        calls.runs == vec![(granted_id.clone(), GRANTED.to_string())]
            && calls.instances == vec![(granted_id, GRANTED.to_string())],
        "the host ran exactly the granted calls, for the token's session",
    );
}

/// The run's stream ends the run when the session goes away: the host's
/// cancellation fires once the client drops the connection.
#[tokio::test]
async fn a_run_whose_session_goes_away_is_cancelled() {
    let log = TestLog::new("a_run_whose_session_goes_away_is_cancelled");
    let daemon = Daemon::start().await;
    let (_, token) = daemon.session(&[&format!("browser-profile:{GRANTED}")]).await;
    let response = reqwest::Client::new()
        .post(format!("{}/api/v1/browser-runs", daemon.session_base))
        .header("authorization", bearer(&token))
        .json(&json!({ "profile": GRANTED, "script": "wait", "timeout_ms": 600000 }))
        .send()
        .await
        .expect("run");
    log.check(
        response.status().is_success(),
        format!("the run started: {}", response.status()),
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while daemon.hosts.calls.lock().unwrap().runs.is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the run never reached the host"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(response);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while daemon.hosts.calls.lock().unwrap().cancelled == 0 {
        log.check(
            tokio::time::Instant::now() < deadline,
            "the host's run was not cancelled after the session went away",
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// What the stand-in view saw.
#[derive(Default)]
struct ViewSeen {
    hosts: Vec<String>,
    origins: Vec<Option<String>>,
    received: Vec<String>,
}

/// A stand-in for the Electron host's remote view, with its checks: the
/// `Host` must name it, the path must carry its token, a WebSocket must not
/// bring a foreign `Origin`. Its page names a script nonce and its loopback
/// address in its policy, as the real one does.
async fn start_view(token: String) -> (u16, Arc<Mutex<ViewSeen>>) {
    use axum::extract::ws::{Message, WebSocketUpgrade};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("view");
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(ViewSeen::default()));
    let authority = format!("127.0.0.1:{port}");
    let page_seen = seen.clone();
    let page_authority = authority.clone();
    let page_token = token.clone();
    let ws_seen = seen.clone();
    let ws_authority = authority.clone();
    let ws_token = token.clone();
    let app = axum::Router::new()
        .route(
            "/handoff/:token",
            axum::routing::get(move |axum::extract::Path(given): axum::extract::Path<String>, headers: HeaderMap| {
                let seen = page_seen.clone();
                let authority = page_authority.clone();
                let token = page_token.clone();
                async move {
                    let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                    seen.lock().unwrap().hosts.push(host.clone());
                    if host != authority || given != token {
                        return (StatusCode::NOT_FOUND, "not found").into_response();
                    }
                    (
                        [
                            ("content-type", "text/html; charset=utf-8".to_string()),
                            (
                                "content-security-policy",
                                format!("default-src 'none'; script-src 'nonce-Tm9uY2U='; style-src 'unsafe-inline'; img-src data:; connect-src ws://{authority} http://{authority}; frame-ancestors 'none'"),
                            ),
                        ],
                        "<!doctype html><canvas id=view></canvas><script nonce=\"Tm9uY2U=\">/* view */</script>",
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/handoff/:token/ws",
            axum::routing::get(
                move |axum::extract::Path(given): axum::extract::Path<String>, headers: HeaderMap, upgrade: WebSocketUpgrade| {
                    let seen = ws_seen.clone();
                    let authority = ws_authority.clone();
                    let token = ws_token.clone();
                    async move {
                        let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                        let origin = headers.get("origin").and_then(|v| v.to_str().ok()).map(str::to_string);
                        {
                            let mut seen = seen.lock().unwrap();
                            seen.hosts.push(host.clone());
                            seen.origins.push(origin.clone());
                        }
                        let foreign = origin.as_deref().is_some_and(|o| o != format!("http://{authority}"));
                        if host != authority || given != token || foreign {
                            return (StatusCode::FORBIDDEN, "forbidden").into_response();
                        }
                        upgrade.on_upgrade(move |mut socket| async move {
                            let _ = socket
                                .send(Message::Text(json!({ "type": "frame", "data": "x" }).to_string()))
                                .await;
                            while let Some(Ok(Message::Text(text))) = socket.recv().await {
                                seen.lock().unwrap().received.push(text.clone());
                                let _ = socket
                                    .send(Message::Text(json!({ "type": "echo", "got": text }).to_string()))
                                    .await;
                            }
                        })
                    }
                },
            ),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (port, seen)
}

/// R5: the person opens a handoff's live page through the daemon, signed in
/// (the desktop app's token, or the WebUI's cookie on the WebUI's own
/// request), from wherever they reach it; everyone else is refused.
#[tokio::test]
async fn the_person_opens_the_live_page_only_through_the_authenticated_proxy() {
    let log = TestLog::new("the_person_opens_the_live_page_only_through_the_authenticated_proxy");
    let daemon = Daemon::start().await;
    let (session_id, token) = daemon.session(&[&format!("browser-profile:{GRANTED}")]).await;
    let view_token = "ef".repeat(32);
    let (view_port, seen) = start_view(view_token.clone()).await;
    let view_url = format!("http://127.0.0.1:{view_port}/handoff/{view_token}");
    let id = daemon.raise_as_host(&session_id, &view_url).await;
    let page = format!("{}/api/v1/notifications/{id}/remote-view", daemon.base);
    let gui = format!("AhUiToken {}", daemon.gui_token());
    let http = reqwest::Client::new();

    // The person's inbox lists the request by role; the URL is the person's.
    let listed: Value = http
        .get(format!(
            "{}/api/v1/notifications?recipient_role=operator",
            daemon.base
        ))
        .header("authorization", &gui)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    log.line(format!("listed: {listed}"));
    log.check(
        listed
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == id.to_string())),
        "the operator role's inbox lists the handoff",
    );
    let anonymous: Value = http
        .get(format!(
            "{}/api/v1/notifications?recipient_role=operator",
            daemon.base
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    log.check(
        !anonymous.to_string().contains(&view_token),
        "a listing without the person's credential never carries the view's token",
    );

    // Refused: no credential, a session's token (main port and session
    // listener), the WebUI cookie on a cross-site request.
    let cookie = daemon.webui_cookie().await;
    for (label, request) in [
        ("none", http.get(&page)),
        (
            "session token",
            http.get(&page).header("authorization", bearer(&token)),
        ),
        (
            "session token on the session listener",
            http.get(format!(
                "{}/api/v1/notifications/{id}/remote-view",
                daemon.session_base
            ))
            .header("authorization", bearer(&token)),
        ),
        (
            "cross-site cookie",
            http.get(&page).header("cookie", &cookie).header("sec-fetch-site", "cross-site"),
        ),
    ] {
        let response = request.send().await.expect("request");
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        log.line(format!("{label}: {status} {body}"));
        log.check(
            matches!(status.as_u16(), 401 | 403)
                && !body.contains("canvas")
                && !body.contains(&view_token),
            format!("{label} is refused, got {status}"),
        );
    }
    // A foreign Host (a page that rebinds its name to this daemon) and a
    // foreign Origin are refused even with the person's credential.
    let response = http
        .get(&page)
        .header("authorization", &gui)
        .header("host", "evil.example")
        .send()
        .await
        .unwrap();
    log.check(
        response.status() == reqwest::StatusCode::MISDIRECTED_REQUEST,
        format!("foreign Host: {}", response.status()),
    );
    let response = http
        .get(&page)
        .header("authorization", &gui)
        .header("origin", "http://evil.example")
        .send()
        .await
        .unwrap();
    log.check(
        response.status() == reqwest::StatusCode::FORBIDDEN,
        format!("foreign Origin: {}", response.status()),
    );
    log.check(
        seen.lock().unwrap().hosts.is_empty(),
        "no refused request reached the view",
    );

    // The person: the page, with the daemon's policy and nothing of the view's address.
    for (label, request) in [
        ("gui token", http.get(&page).header("authorization", &gui)),
        (
            "webui cookie",
            http.get(&page)
                .header("cookie", &cookie)
                .header("sec-fetch-site", "same-origin"),
        ),
    ] {
        let response = request.send().await.expect("page");
        let status = response.status();
        let csp = response
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let headers = format!("{:?}", response.headers());
        let body = response.text().await.unwrap_or_default();
        log.line(format!("{label}: {status} csp={csp} body={body}"));
        log.check(
            status.is_success() && body.contains("<canvas"),
            format!("{label}: the control page, got {status}"),
        );
        log.check(
            csp.contains("script-src 'nonce-Tm9uY2U='")
                && csp.contains(&format!(
                    "connect-src 'self' ws://{0} wss://{0};",
                    daemon.main_authority
                ))
                && csp.contains("frame-ancestors 'none'")
                && !csp.contains(&view_port.to_string()),
            format!("{label}: the daemon's policy for its own origin: {csp}"),
        );
        log.check(
            !body.contains(&view_token)
                && !headers.contains(&view_token)
                && !csp.contains(&view_token),
            format!("{label}: the view's token never reaches the person's browser"),
        );
    }
    log.check(
        seen.lock()
            .unwrap()
            .hosts
            .iter()
            .all(|host| *host == format!("127.0.0.1:{view_port}")),
        "the daemon addressed the view by its own address",
    );

    // The WebSocket: refused without an Origin or with a foreign one, or
    // without the person's credential; relayed both ways otherwise.
    let ws_url = format!(
        "ws://{}/api/v1/notifications/{id}/remote-view/ws",
        daemon.main_authority
    );
    let own_origin = format!("http://{}", daemon.main_authority);
    let open = |authorization: Option<String>, origin: Option<String>| {
        let ws_url = ws_url.clone();
        async move {
            use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
            let mut request = ws_url.into_client_request().unwrap();
            if let Some(authorization) = authorization {
                request.headers_mut().insert("authorization", authorization.parse().unwrap());
            }
            if let Some(origin) = origin {
                request.headers_mut().insert("origin", origin.parse().unwrap());
            }
            tokio_tungstenite::connect_async(request).await
        }
    };
    for (label, authorization, origin) in [
        ("no origin", Some(gui.clone()), None),
        (
            "foreign origin",
            Some(gui.clone()),
            Some("http://evil.example".to_string()),
        ),
        ("no credential", None, Some(own_origin.clone())),
        (
            "session token",
            Some(bearer(&token)),
            Some(own_origin.clone()),
        ),
    ] {
        let refused = open(authorization, origin).await;
        log.line(format!("ws {label}: {:?}", refused.as_ref().err()));
        log.check(refused.is_err(), format!("ws {label} is refused"));
    }
    let (mut socket, _) =
        open(Some(gui.clone()), Some(own_origin)).await.expect("the person's socket");
    let first = tokio::time::timeout(Duration::from_secs(10), socket.next())
        .await
        .expect("frame")
        .expect("frame")
        .expect("frame");
    log.check(
        first.to_text().unwrap_or_default().contains("\"frame\""),
        format!("the view's frame is relayed: {first:?}"),
    );
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            json!({ "type": "done" }).to_string(),
        ))
        .await
        .expect("send");
    let echo = tokio::time::timeout(Duration::from_secs(10), socket.next())
        .await
        .expect("echo")
        .expect("echo")
        .expect("echo");
    log.check(
        echo.to_text().unwrap_or_default().contains("echo"),
        format!("the person's press is relayed: {echo:?}"),
    );
    let (pressed, no_origin) = {
        let saw = seen.lock().unwrap();
        (
            saw.received.iter().any(|text| text.contains("done")),
            saw.origins.iter().all(Option::is_none),
        )
    };
    log.check(
        pressed && no_origin,
        "the view received the press, and never the browser's Origin",
    );

    // A handoff that ended has no live page.
    let store = daemon.store();
    let registry = SinkRegistry::new();
    registry.register(Arc::new(WebUiInboxSink::new(store.clone())));
    ah_notification_routing::retract_open_notification(&store, &registry, ORG, id)
        .await
        .expect("withdraw");
    let response = http.get(&page).header("authorization", &gui).send().await.unwrap();
    log.check(
        response.status() == reqwest::StatusCode::NOT_FOUND,
        format!("an ended handoff has no live page: {}", response.status()),
    );
}
