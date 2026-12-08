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
    SessionBrowserHosts, SessionBrowserNetwork,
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
    /// The sessions that created instances and have not been ended.
    kept: Vec<BrowserHostCaller>,
    /// The sessions the reaper ended.
    ended: Vec<String>,
    /// The network of each call that reached the host.
    networks: Vec<SessionBrowserNetwork>,
    /// The sessions with a `wait` run still going, one entry per run.
    running: Vec<String>,
    /// As `ah daemon`'s hosts do: `end_session` answers `Busy` while a run of
    /// the session is still going (set by the tests that need it).
    busy_while_running: bool,
    /// `end_session` fails (a host that cannot stop the instances).
    end_session_fails: bool,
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
        self.calls.lock().unwrap().networks.push(caller.network);
        if request.script == "wait" {
            self.calls.lock().unwrap().running.push(caller.session_id.clone());
            cancel.cancelled().await;
            let mut calls = self.calls.lock().unwrap();
            calls.cancelled += 1;
            if let Some(index) = calls.running.iter().position(|id| *id == caller.session_id) {
                calls.running.remove(index);
            }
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
        {
            let mut calls = self.calls.lock().unwrap();
            calls.networks.push(caller.network);
            if !calls.kept.iter().any(|kept| kept.session_id == caller.session_id) {
                calls.kept.push(caller.clone());
            }
        }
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

    fn sessions_with_instances(&self) -> Vec<BrowserHostCaller> {
        self.calls.lock().unwrap().kept.clone()
    }

    async fn end_session(&self, caller: &BrowserHostCaller) -> Result<(), BrowserHostError> {
        let mut calls = self.calls.lock().unwrap();
        if calls.end_session_fails {
            return Err(BrowserHostError::Unavailable(
                "the fake host cannot stop it".into(),
            ));
        }
        if calls.busy_while_running && calls.running.contains(&caller.session_id) {
            return Err(BrowserHostError::Busy(
                "a run of the session is still going".into(),
            ));
        }
        calls.kept.retain(|kept| kept.session_id != caller.session_id);
        calls.ended.push(caller.session_id.clone());
        Ok(())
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
        // As `ah daemon` does: an ended session's kept instances stop.
        let _ = ah_rest_server::browser_hosts::spawn_session_reaper(state.clone());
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
        self.session_with_sandbox(sources, None).await
    }

    /// [`Self::session`] for a session launched with `sandbox`.
    async fn session_with_sandbox(
        &self,
        sources: &[&str],
        sandbox: Option<ah_config_types::sandbox::SandboxConfig>,
    ) -> (String, String) {
        let mut request = task_request();
        request.sandbox = sandbox;
        let id = self
            .state
            .session_store
            .create_session(&request)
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

    /// End session `id`, as its launch's end records it.
    async fn end_session(&self, id: &str) {
        let mut session =
            self.state.session_store.get_session(id).await.expect("get").expect("session");
        session.session.status = ah_rest_api_contract::SessionStatus::Completed;
        self.state.session_store.update_session(id, &session).await.expect("update");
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
    /// for `session`, with `view_url` (the host's own remote view), attested
    /// by a helper the daemon registered (`ah_rest_server::handoff_hosts`).
    /// The returned registration keeps the helper running.
    async fn raise_as_host(
        &self,
        session: &str,
        view_url: &str,
    ) -> (
        uuid::Uuid,
        ah_rest_server::handoff_hosts::HelperRegistration,
    ) {
        let helper = self.state.handoff_hosts.register_helper(ORG, session);
        let key = hex::decode(helper.key_hex.as_str()).expect("key");
        let attestation = json!({
            "id": helper.id,
            "mac": ah_notification_routing::session_handoff::host_attestation(&key, ORG, session, view_url),
        });
        (
            self.raise(session, view_url, Some(attestation)).await,
            helper,
        )
    }

    /// Raise a handoff of `session` with `view_url` and, when given, the
    /// `raised_by_host` attestation, through the notification library: what
    /// any process that reaches the store or the loopback REST port can do.
    async fn raise(&self, session: &str, view_url: &str, attestation: Option<Value>) -> uuid::Uuid {
        self.raise_for(Some(session), view_url, attestation).await
    }

    /// [`Self::raise`], naming `session` when given and no session at all
    /// otherwise (a person's terminal command, `ah browser real-sites
    /// sign-in`).
    async fn raise_for(
        &self,
        session: Option<&str>,
        view_url: &str,
        attestation: Option<Value>,
    ) -> uuid::Uuid {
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
        if let Some(session) = session {
            extras.insert(RAISED_BY_SESSION_EXTRAS_KEY.to_string(), json!(session));
        }
        if let Some(attestation) = attestation {
            extras.insert(
                ah_notification_routing::session_handoff::RAISED_BY_HOST_EXTRAS_KEY.to_string(),
                attestation,
            );
        }
        extras.insert(
            "handoff".to_string(),
            json!({ "schema_version": 1, "handoff_id": format!("hra-{}", session.unwrap_or("terminal")), "profile": GRANTED, "outcome": "pending" }),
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
        extensions: None,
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
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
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
                        "<!doctype html><html><head><title>view</title></head><body><canvas id=view></canvas><script nonce=\"Tm9uY2U=\">/* view */</script></body></html>",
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
    let (id, _helper) = daemon.raise_as_host(&session_id, &view_url).await;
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

/// The page of `id` through the daemon with the person's credential: its
/// status, its policy and its body.
async fn person_page(daemon: &Daemon, id: uuid::Uuid) -> (reqwest::StatusCode, String, String) {
    let response = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/notifications/{id}/remote-view",
            daemon.base
        ))
        .header("authorization", format!("AhUiToken {}", daemon.gui_token()))
        .send()
        .await
        .expect("page");
    let status = response.status();
    let csp = response
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    (status, csp, response.text().await.unwrap_or_default())
}

/// The one-time socket ticket the daemon put in a proxied page.
fn page_ticket(page: &str) -> Option<String> {
    let marker = r#"<meta name="ah-view-ticket" content=""#;
    let rest = &page[page.find(marker)? + marker.len()..];
    Some(rest[..rest.find('"')?].to_string())
}

/// Issue 2026-11-14 (local network), the proxy half: the daemon serves a
/// handoff's live page only for a request one of its running browser
/// helpers raised, and serves it in an opaque origin. A person-answered
/// request with a view-shaped URL that no helper attested (inserted through
/// the notification library, or by an unauthenticated caller through the
/// loopback `POST /api/v1/notifications`), one attested for another view,
/// and one whose helper has ended get no page. The page served for a real
/// one runs under CSP `sandbox allow-scripts` and carries a one-time ticket
/// its socket presents with `Origin: null`.
#[tokio::test]
async fn the_proxy_serves_only_a_handoff_a_running_helper_raised() {
    let log = TestLog::new("the_proxy_serves_only_a_handoff_a_running_helper_raised");
    let daemon = Daemon::start().await;
    let (session_id, _) = daemon.session(&[&format!("browser-profile:{GRANTED}")]).await;
    let view_token = "ab".repeat(32);
    let (view_port, seen) = start_view(view_token.clone()).await;
    let view_url = format!("http://127.0.0.1:{view_port}/handoff/{view_token}");

    // Forged: no attestation, through the library.
    let forged = daemon.raise(&session_id, &view_url, None).await;
    // Forged: the loopback REST port, no credential.
    let opts = RequestHumanAttentionOpts {
        session_id: "b-forged".to_string(),
        script: "forged".to_string(),
        kind: AttentionKind::Captcha,
        title: "Bot check".to_string(),
        body: None,
        body_format: ContentFormat::Text,
        urgency: Urgency::High,
        expect_response: true,
        response_schema: None,
        expires_in_secs: Some(600),
        visual_handoff_url: Some(view_url.clone()),
        answer_by_person: true,
    };
    let mut body = build_new_notification(&handoff_recipient(ORG), &opts);
    body.payload
        .extras
        .as_object_mut()
        .expect("extras")
        .insert(RAISED_BY_SESSION_EXTRAS_KEY.to_string(), json!(session_id));
    let posted = reqwest::Client::new()
        .post(format!("{}/api/v1/notifications", daemon.base))
        .json(&body)
        .send()
        .await
        .expect("post");
    let posted_status = posted.status();
    let posted: Value = posted.json().await.unwrap_or(Value::Null);
    log.line(format!("loopback POST: {posted_status} {posted}"));
    // Attested, but for another view than the request names.
    let helper = daemon.state.handoff_hosts.register_helper(ORG, &session_id);
    let key = hex::decode(helper.key_hex.as_str()).expect("key");
    let other_view = format!("http://127.0.0.1:{}/handoff/{view_token}", view_port + 1);
    let misattested = daemon
        .raise(
            &session_id,
            &view_url,
            Some(json!({
                "id": helper.id,
                "mac": ah_notification_routing::session_handoff::host_attestation(&key, ORG, &session_id, &other_view),
            })),
        )
        .await;
    let mut refused = vec![("library", forged), ("mis-attested", misattested)];
    if let Some(id) = posted["id"].as_str().and_then(|id| uuid::Uuid::parse_str(id).ok()) {
        refused.push(("loopback POST", id));
    }
    for (label, id) in refused {
        let (status, _, body) = person_page(&daemon, id).await;
        log.line(format!("{label}: {status} {body:.120}"));
        log.check(
            status == reqwest::StatusCode::NOT_FOUND && !body.contains("canvas"),
            format!("{label}: a handoff no running helper raised has no live page ({status})"),
        );
    }
    log.check(
        seen.lock().unwrap().hosts.is_empty(),
        "no unattested request reached the view",
    );

    // The real one: served, sandboxed, with a ticket.
    let (id, helper) = daemon.raise_as_host(&session_id, &view_url).await;
    let (status, csp, page) = person_page(&daemon, id).await;
    log.line(format!("attested: {status} {csp} {page}"));
    log.check(
        status.is_success()
            && page.contains("<canvas")
            && csp.starts_with("sandbox allow-scripts;")
            && !csp.contains("allow-same-origin"),
        format!("the attested handoff is served in an opaque origin: {status} {csp}"),
    );
    let ticket = page_ticket(&page);
    log.check(ticket.is_some(), "the page carries its socket's ticket");
    let ticket = ticket.unwrap_or_default();
    let open = |query: String, origin: &'static str| {
        let url = format!(
            "ws://{}/api/v1/notifications/{id}/remote-view/ws{query}",
            daemon.main_authority
        );
        async move {
            use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
            let mut request = url.into_client_request().unwrap();
            request.headers_mut().insert("origin", origin.parse().unwrap());
            tokio_tungstenite::connect_async(request).await
        }
    };
    log.check(
        open(String::new(), "null").await.is_err(),
        "an opaque origin's socket without a ticket is refused",
    );
    log.check(
        open("?ticket=00".to_string(), "null").await.is_err(),
        "a wrong ticket is refused",
    );
    log.check(
        open(format!("?ticket={ticket}"), "http://evil.example").await.is_err(),
        "a ticket from a foreign Origin is refused",
    );
    let (mut socket, _) =
        open(format!("?ticket={ticket}"), "null").await.expect("the page's own socket");
    let first = tokio::time::timeout(Duration::from_secs(10), socket.next())
        .await
        .expect("frame")
        .expect("frame")
        .expect("frame");
    log.check(
        first.to_text().unwrap_or_default().contains("\"frame\""),
        format!("the page's socket is relayed: {first:?}"),
    );
    drop(socket);
    log.check(
        open(format!("?ticket={ticket}"), "null").await.is_err(),
        "a ticket opens one socket",
    );
    // The helper ends: its handoff is no longer served.
    drop(helper);
    let (status, _, _) = person_page(&daemon, id).await;
    log.check(
        status == reqwest::StatusCode::NOT_FOUND,
        format!("a handoff whose helper has ended has no live page: {status}"),
    );
}

/// `POST /api/v1/browser-handoff-hosts` with `headers` (name, value):
/// its status, `Cache-Control` and body.
async fn register_terminal(
    daemon: &Daemon,
    headers: &[(&str, String)],
) -> (reqwest::StatusCode, String, Value) {
    let mut request =
        reqwest::Client::new().post(format!("{}/api/v1/browser-handoff-hosts", daemon.base));
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let response = request.send().await.expect("register");
    let status = response.status();
    let cache = response
        .headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let body = response.json().await.unwrap_or(Value::Null);
    (status, cache, body)
}

/// AQ6 (a terminal sign-in's view through the daemon): a person's terminal
/// command registers as the host of its handoff's view only with the
/// person's `AhUiToken`. No credential, the WebUI cookie (or its secret
/// presented as a token), a made-up token, a session's capability token, a
/// page's `Origin` (also `null`) or a foreign `Host` (DNS rebinding) is
/// refused. The registration it gets attests only its own sessionless
/// request (not one naming a session), is removed only by the token that
/// made it, attests nothing once that token is revoked (the control
/// connection that minted it closed), and at most 16 live registrations
/// exist at once, a revoked token's making room.
#[tokio::test]
async fn a_terminal_registration_takes_only_the_persons_token_and_lives_with_it() {
    let log =
        TestLog::new("a_terminal_registration_takes_only_the_persons_token_and_lives_with_it");
    let daemon = Daemon::start().await;
    let token = daemon.gui_token();
    let ui = format!("AhUiToken {token}");
    let cookie = daemon.webui_cookie().await;
    let cookie_secret = cookie.trim_start_matches("ah_ui_session=").to_string();
    let (_, session_token) = daemon.session(&[&format!("browser-profile:{GRANTED}")]).await;
    let refused: Vec<(&str, Vec<(&str, String)>)> = vec![
        ("no credential", vec![]),
        ("the WebUI cookie", vec![("cookie", cookie.clone())]),
        // As the WebUI's own page would send it (Fetch Metadata saying
        // same-origin), so only the route's refusal of the cookie stops it.
        (
            "the WebUI cookie, same-origin",
            vec![
                ("cookie", cookie.clone()),
                ("sec-fetch-site", "same-origin".to_string()),
            ],
        ),
        (
            "the cookie's secret as a token",
            vec![("authorization", format!("AhUiToken {cookie_secret}"))],
        ),
        (
            "a made-up token",
            vec![("authorization", format!("AhUiToken {}", "ab".repeat(32)))],
        ),
        (
            "a session's token",
            vec![("authorization", bearer(&session_token))],
        ),
        (
            "a page's Origin",
            vec![
                ("authorization", ui.clone()),
                ("origin", daemon.base.clone()),
            ],
        ),
        (
            "an opaque Origin",
            vec![
                ("authorization", ui.clone()),
                ("origin", "null".to_string()),
            ],
        ),
        (
            "a foreign Host",
            vec![
                ("authorization", ui.clone()),
                ("host", "rebound.example".to_string()),
            ],
        ),
    ];
    for (label, headers) in refused {
        let (status, _, body) = register_terminal(&daemon, &headers).await;
        log.line(format!("{label}: {status} {body}"));
        log.check(
            status.is_client_error() && body.get("key").is_none(),
            format!("{label}: refused ({status})"),
        );
    }

    let (status, cache, registered) =
        register_terminal(&daemon, &[("authorization", ui.clone())]).await;
    log.line(format!(
        "registered: {status} {cache} id={}",
        registered["id"]
    ));
    let id = registered["id"].as_str().unwrap_or_default().to_string();
    let key_hex = registered["key"].as_str().unwrap_or_default().to_string();
    log.check(
        status == reqwest::StatusCode::OK
            && cache == "no-store"
            && !id.is_empty()
            && key_hex.len() == 64
            && registered["org"] == ORG,
        format!("the person's token registers: {status} {cache}"),
    );
    let key = hex::decode(&key_hex).expect("key");

    let view_token = "cd".repeat(32);
    let (view_port, _seen) = start_view(view_token.clone()).await;
    let view_url = format!("http://127.0.0.1:{view_port}/handoff/{view_token}");
    let terminal_mac = |session: &str| {
        json!({
            "id": id,
            "mac": ah_notification_routing::session_handoff::host_attestation(&key, ORG, session, &view_url),
        })
    };
    let (session_id, _) = daemon.session(&[&format!("browser-profile:{GRANTED}")]).await;
    let sessionless = daemon.raise_for(None, &view_url, Some(terminal_mac(""))).await;
    let for_a_session = daemon.raise(&session_id, &view_url, Some(terminal_mac(&session_id))).await;
    let (status, _, page) = person_page(&daemon, sessionless).await;
    log.check(
        status.is_success() && page_ticket(&page).is_some(),
        format!("the terminal's own sessionless request is served: {status}"),
    );
    let (status, _, _) = person_page(&daemon, for_a_session).await;
    log.check(
        status == reqwest::StatusCode::NOT_FOUND,
        format!("a terminal key attests no session's request: {status}"),
    );

    // Only the token that made it removes it.
    let delete = |id: String, authorization: String| {
        let base = daemon.base.clone();
        async move {
            reqwest::Client::new()
                .delete(format!("{base}/api/v1/browser-handoff-hosts/{id}"))
                .header("authorization", authorization)
                .send()
                .await
                .expect("delete")
                .status()
        }
    };
    let other = format!("AhUiToken {}", daemon.gui_token());
    let status = delete(id.clone(), other.clone()).await;
    log.check(
        status == reqwest::StatusCode::NOT_FOUND,
        format!("another token cannot remove it: {status}"),
    );
    let (status, _, _) = person_page(&daemon, sessionless).await;
    log.check(status.is_success(), format!("still served: {status}"));

    // The token is revoked (its control connection closed): nothing more.
    daemon
        .state
        .ui_auth
        .revoke(&ah_rest_server::data_auth::UiSecretId::of(&token))
        .expect("revoke");
    let (status, _, _) = person_page(&daemon, sessionless).await;
    log.check(
        status == reqwest::StatusCode::NOT_FOUND,
        format!("a revoked token's registration attests nothing: {status}"),
    );

    // Removed by its own token: nothing more either.
    let second_token = daemon.gui_token();
    let (_, _, second) = register_terminal(
        &daemon,
        &[("authorization", format!("AhUiToken {second_token}"))],
    )
    .await;
    let second_id = second["id"].as_str().unwrap_or_default().to_string();
    let second_key = hex::decode(second["key"].as_str().unwrap_or_default()).expect("key");
    let second_request = daemon
        .raise_for(
            None,
            &view_url,
            Some(json!({
                "id": second_id,
                "mac": ah_notification_routing::session_handoff::host_attestation(&second_key, ORG, "", &view_url),
            })),
        )
        .await;
    let (status, _, _) = person_page(&daemon, second_request).await;
    log.check(
        status.is_success(),
        format!("the second is served: {status}"),
    );
    let status = delete(second_id.clone(), format!("AhUiToken {second_token}")).await;
    log.check(
        status == reqwest::StatusCode::NO_CONTENT,
        format!("its own token removes it: {status}"),
    );
    let (status, _, _) = person_page(&daemon, second_request).await;
    log.check(
        status == reqwest::StatusCode::NOT_FOUND,
        format!("a removed registration attests nothing: {status}"),
    );

    // At most 16 live at once; a revoked token's registration makes room.
    let tokens: Vec<String> = (0..16).map(|_| daemon.gui_token()).collect();
    for token in &tokens {
        let (status, _, _) =
            register_terminal(&daemon, &[("authorization", format!("AhUiToken {token}"))]).await;
        log.check(
            status.is_success(),
            format!("a live registration: {status}"),
        );
    }
    let extra = format!("AhUiToken {}", daemon.gui_token());
    let (status, _, body) = register_terminal(&daemon, &[("authorization", extra.clone())]).await;
    log.check(
        status == reqwest::StatusCode::SERVICE_UNAVAILABLE && body.get("key").is_none(),
        format!("a seventeenth is refused: {status}"),
    );
    daemon
        .state
        .ui_auth
        .revoke(&ah_rest_server::data_auth::UiSecretId::of(&tokens[0]))
        .expect("revoke");
    let (status, _, _) = register_terminal(&daemon, &[("authorization", extra)]).await;
    log.check(
        status.is_success(),
        format!("a revoked token's registration made room: {status}"),
    );
}

/// Issue 2026-11-14 (local network), the no-network half: a session whose
/// sandbox has no network (`--allow-network false`) drives no browser: a run
/// and a new instance are refused (`403`) and the host is never asked, so the
/// session never gains the web through the daemon. A session with the
/// network gets the public network (`SessionBrowserNetwork::Public`), which
/// the host is told.
#[tokio::test]
async fn a_session_without_network_drives_no_browser() {
    let log = TestLog::new("a_session_without_network_drives_no_browser");
    let daemon = Daemon::start().await;
    let grant = format!("browser-profile:{GRANTED}");
    let sandbox = |allow_network: bool| ah_config_types::sandbox::SandboxConfig {
        allow_network: Some(allow_network),
        ..Default::default()
    };
    let (_, offline) = daemon.session_with_sandbox(&[&grant], Some(sandbox(false))).await;
    for (path, body) in [
        (
            "/api/v1/browser-runs",
            json!({ "profile": GRANTED, "script": "return 1", "timeout_ms": 1000 }),
        ),
        ("/api/v1/browser-instances", json!({ "profile": GRANTED })),
    ] {
        let response = reqwest::Client::new()
            .post(format!("{}{path}", daemon.session_base))
            .header("authorization", bearer(&offline))
            .json(&body)
            .send()
            .await
            .expect("call");
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        log.line(format!("offline {path}: {status} {text}"));
        log.check(
            status == reqwest::StatusCode::FORBIDDEN && text.contains("--allow-network"),
            format!("{path}: a session without network is refused: {status}"),
        );
    }
    log.check(
        daemon.hosts.calls.lock().unwrap().networks.is_empty(),
        "the host was never asked for a session without network",
    );
    let (_, online) = daemon.session_with_sandbox(&[&grant], Some(sandbox(true))).await;
    let (_, unsandboxed) = daemon.session(&[&grant]).await;
    for token in [&online, &unsandboxed] {
        let response = reqwest::Client::new()
            .post(format!("{}/api/v1/browser-instances", daemon.session_base))
            .header("authorization", bearer(token))
            .json(&json!({ "profile": GRANTED }))
            .send()
            .await
            .expect("call");
        log.check(
            response.status().is_success(),
            format!(
                "a session with network drives its profile: {}",
                response.status()
            ),
        );
    }
    log.check(
        daemon.hosts.calls.lock().unwrap().networks
            == vec![SessionBrowserNetwork::Public, SessionBrowserNetwork::Public],
        "the host is told the session's network is the public one",
    );
}

/// Issue 2026-11-14 (an executor-launched session's browser network ignores
/// the Extras clamp), measured: a stored session whose request allows the
/// network gets the public network for its browser, although its launch may
/// run the sandbox with none (an Extras clamp) or a host allowlist. Once the
/// launch reports the narrowing (`POST /api/v1/browser-network`, as `ah agent
/// start` does before the agent starts) the session drives no browser; the
/// route never widens (a token is also the agent's), takes only the session
/// token, and narrows only the calling session.
#[tokio::test]
async fn an_executor_launch_narrows_its_sessions_browser_network() {
    let log = TestLog::new("an_executor_launch_narrows_its_sessions_browser_network");
    let daemon = Daemon::start().await;
    let grant = format!("browser-profile:{GRANTED}");
    let sandbox = ah_config_types::sandbox::SandboxConfig {
        allow_network: Some(true),
        ..Default::default()
    };
    let (_, clamped) = daemon.session_with_sandbox(&[&grant], Some(sandbox.clone())).await;
    let (_, other) = daemon.session_with_sandbox(&[&grant], Some(sandbox)).await;
    let base = daemon.session_base.clone();
    let instance = |token: String| {
        let base = base.clone();
        async move {
            reqwest::Client::new()
                .post(format!("{base}/api/v1/browser-instances"))
                .header("authorization", bearer(&token))
                .json(&json!({ "profile": GRANTED }))
                .send()
                .await
                .expect("call")
        }
    };
    let narrow = |token: Option<String>, network: &str| {
        let mut request = reqwest::Client::new()
            .post(format!("{}/api/v1/browser-network", daemon.session_base))
            .json(&json!({ "network": network }));
        if let Some(token) = token {
            request = request.header("authorization", bearer(&token));
        }
        request.send()
    };

    // Before the report: the stored request's network, the public one.
    let before = instance(clamped.clone()).await;
    log.check(
        before.status().is_success(),
        format!("before: {}", before.status()),
    );
    log.check(
        daemon.hosts.calls.lock().unwrap().networks == vec![SessionBrowserNetwork::Public],
        "without the report the browser gets the stored request's public network",
    );
    let _ = reqwest::Client::new()
        .delete(format!(
            "{}/api/v1/browser-instances/{GRANTED}",
            daemon.session_base
        ))
        .header("authorization", bearer(&clamped))
        .send()
        .await;

    // Widening, and a call without the session token, are refused.
    let widen = narrow(Some(clamped.clone()), "public").await.expect("widen");
    log.check(
        widen.status() == reqwest::StatusCode::BAD_REQUEST,
        format!(
            "a session cannot widen its browser network: {}",
            widen.status()
        ),
    );
    let anonymous = narrow(None, "none").await.expect("anonymous");
    log.check(
        anonymous.status() == reqwest::StatusCode::UNAUTHORIZED
            || anonymous.status() == reqwest::StatusCode::FORBIDDEN,
        format!("the route takes the session token: {}", anonymous.status()),
    );

    let narrowed = narrow(Some(clamped.clone()), "none").await.expect("narrow");
    log.check(
        narrowed.status().is_success(),
        format!("narrow: {}", narrowed.status()),
    );
    let after = instance(clamped.clone()).await;
    let status = after.status();
    let text = after.text().await.unwrap_or_default();
    log.line(format!("after: {status} {text}"));
    log.check(
        status == reqwest::StatusCode::FORBIDDEN && text.contains("no network"),
        format!("a narrowed session drives no browser: {status}"),
    );
    let run = reqwest::Client::new()
        .post(format!("{}/api/v1/browser-runs", daemon.session_base))
        .header("authorization", bearer(&clamped))
        .json(&json!({ "profile": GRANTED, "script": "return 1", "timeout_ms": 1000 }))
        .send()
        .await
        .expect("run");
    log.check(
        run.status() == reqwest::StatusCode::FORBIDDEN,
        format!("nor runs a script: {}", run.status()),
    );
    // A later widening does not undo it.
    let widen = narrow(Some(clamped.clone()), "public").await.expect("widen again");
    log.check(
        widen.status() == reqwest::StatusCode::BAD_REQUEST,
        "still no widening",
    );
    let still = instance(clamped).await;
    log.check(
        still.status() == reqwest::StatusCode::FORBIDDEN,
        "still narrowed",
    );

    // Another session keeps its own network.
    let others = instance(other).await;
    log.check(
        others.status().is_success(),
        format!("other: {}", others.status()),
    );
    log.check(
        daemon.hosts.calls.lock().unwrap().networks
            == vec![SessionBrowserNetwork::Public, SessionBrowserNetwork::Public],
        "the host was not asked for the narrowed session",
    );
}

/// A resumed session's kept instance keeps the network it started with: an
/// instance kept from an earlier turn, started while the session's browser
/// had the public network, must not outlive a narrowing to none (its
/// Electron host reads the network once, at start). The narrowing route
/// stops the session's kept instances before it answers, and a run started
/// with the public network is stopped by the route's watch; another
/// session's instance is untouched.
#[tokio::test]
async fn a_narrowed_sessions_kept_instance_and_running_run_are_stopped() {
    let log = TestLog::new("a_narrowed_sessions_kept_instance_and_running_run_are_stopped");
    let daemon = Daemon::start().await;
    let grant = format!("browser-profile:{GRANTED}");
    let sandbox = ah_config_types::sandbox::SandboxConfig {
        allow_network: Some(true),
        ..Default::default()
    };
    let (session_id, token) = daemon.session_with_sandbox(&[&grant], Some(sandbox.clone())).await;
    let (other_id, other) = daemon.session_with_sandbox(&[&grant], Some(sandbox)).await;
    // As `ah daemon`'s hosts: a session is not ended while a run of it goes
    // on, so the narrowing must wait for the watch to stop the run.
    daemon.hosts.calls.lock().unwrap().busy_while_running = true;
    for token in [&token, &other] {
        let created = reqwest::Client::new()
            .post(format!("{}/api/v1/browser-instances", daemon.session_base))
            .header("authorization", bearer(token))
            .json(&json!({ "profile": GRANTED }))
            .send()
            .await
            .expect("instance");
        log.check(
            created.status().is_success(),
            format!("an earlier turn keeps an instance: {}", created.status()),
        );
    }
    // A run of the earlier turn is still going, with its connection open.
    let running = reqwest::Client::new()
        .post(format!("{}/api/v1/browser-runs", daemon.session_base))
        .header("authorization", bearer(&token))
        .json(&json!({ "profile": GRANTED, "script": "wait", "timeout_ms": 600000 }))
        .send()
        .await
        .expect("run");
    log.check(running.status().is_success(), "the run started");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while daemon.hosts.calls.lock().unwrap().runs.is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the run never reached the host"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // The resumed launch narrows the session's browser network.
    let narrowed = reqwest::Client::new()
        .post(format!("{}/api/v1/browser-network", daemon.session_base))
        .header("authorization", bearer(&token))
        .json(&json!({ "network": "none" }))
        .send()
        .await
        .expect("narrow");
    log.check(
        narrowed.status().is_success(),
        format!("narrow: {}", narrowed.status()),
    );
    {
        let calls = daemon.hosts.calls.lock().unwrap();
        log.line(format!("ended after the narrowing: {:?}", calls.ended));
        log.check(
            calls.ended.contains(&session_id),
            "the narrowed session's kept instance was stopped before the narrowing was answered",
        );
        log.check(
            !calls.ended.contains(&other_id)
                && calls.kept.iter().any(|kept| kept.session_id == other_id),
            "another session's instance is untouched",
        );
    }
    let narrowed_at = tokio::time::Instant::now();
    while daemon.hosts.calls.lock().unwrap().cancelled == 0 {
        log.check(
            narrowed_at.elapsed() < Duration::from_secs(5),
            "a run started with the public network went on after the narrowing",
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let text = tokio::time::timeout(Duration::from_secs(10), running.text())
        .await
        .expect("the stream ends")
        .unwrap_or_default();
    log.check(
        text.contains("\"error\""),
        "the run's stream ends with an error",
    );
}

/// A narrowing whose kept instances cannot be stopped fails (`503`), so the
/// launch does not start its agent; the narrowing stays recorded, so the
/// session drives no browser afterwards.
#[tokio::test]
async fn a_narrowing_whose_instances_cannot_be_stopped_fails() {
    let log = TestLog::new("a_narrowing_whose_instances_cannot_be_stopped_fails");
    let daemon = Daemon::start().await;
    let grant = format!("browser-profile:{GRANTED}");
    let sandbox = ah_config_types::sandbox::SandboxConfig {
        allow_network: Some(true),
        ..Default::default()
    };
    let (session_id, token) = daemon.session_with_sandbox(&[&grant], Some(sandbox)).await;
    let created = reqwest::Client::new()
        .post(format!("{}/api/v1/browser-instances", daemon.session_base))
        .header("authorization", bearer(&token))
        .json(&json!({ "profile": GRANTED }))
        .send()
        .await
        .expect("instance");
    log.check(
        created.status().is_success(),
        "an earlier turn keeps an instance",
    );
    daemon.hosts.calls.lock().unwrap().end_session_fails = true;
    let narrowed = reqwest::Client::new()
        .post(format!("{}/api/v1/browser-network", daemon.session_base))
        .header("authorization", bearer(&token))
        .json(&json!({ "network": "none" }))
        .send()
        .await
        .expect("narrow");
    log.check(
        narrowed.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE,
        format!(
            "a narrowing that cannot stop the instance fails: {}",
            narrowed.status()
        ),
    );
    log.check(
        !daemon.hosts.calls.lock().unwrap().ended.contains(&session_id),
        "the fake host stopped nothing",
    );
    let browse = reqwest::Client::new()
        .post(format!("{}/api/v1/browser-instances", daemon.session_base))
        .header("authorization", bearer(&token))
        .json(&json!({ "profile": GRANTED }))
        .send()
        .await
        .expect("instance");
    log.check(
        browse.status() == reqwest::StatusCode::FORBIDDEN,
        format!("the narrowing stays recorded: {}", browse.status()),
    );
}

/// A session whose stored record no longer allows the network (a resumed
/// session's may not) has its running run stopped by the run's watch and its
/// kept instance stopped by the reaper, with no narrowing report at all.
#[tokio::test]
async fn a_session_whose_record_loses_the_network_has_its_browser_stopped() {
    let log = TestLog::new("a_session_whose_record_loses_the_network_has_its_browser_stopped");
    let daemon = Daemon::start().await;
    let grant = format!("browser-profile:{GRANTED}");
    let sandbox = ah_config_types::sandbox::SandboxConfig {
        allow_network: Some(true),
        ..Default::default()
    };
    let (session_id, token) = daemon.session_with_sandbox(&[&grant], Some(sandbox)).await;
    let created = reqwest::Client::new()
        .post(format!("{}/api/v1/browser-instances", daemon.session_base))
        .header("authorization", bearer(&token))
        .json(&json!({ "profile": GRANTED }))
        .send()
        .await
        .expect("instance");
    log.check(
        created.status().is_success(),
        "the session keeps an instance",
    );
    let running = reqwest::Client::new()
        .post(format!("{}/api/v1/browser-runs", daemon.session_base))
        .header("authorization", bearer(&token))
        .json(&json!({ "profile": GRANTED, "script": "wait", "timeout_ms": 600000 }))
        .send()
        .await
        .expect("run");
    log.check(running.status().is_success(), "the run started");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while daemon.hosts.calls.lock().unwrap().running.is_empty() {
        log.check(
            tokio::time::Instant::now() < deadline,
            "the run never reached the host",
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Two reaper rounds pass with the network: nothing is stopped.
    tokio::time::sleep(ah_rest_server::browser_hosts::SESSION_REAP_INTERVAL * 2).await;
    log.check(
        daemon.hosts.calls.lock().unwrap().ended.is_empty()
            && daemon.hosts.calls.lock().unwrap().cancelled == 0,
        "a session with the network keeps its browser",
    );

    let mut stored = daemon
        .state
        .session_store
        .get_session(&session_id)
        .await
        .expect("get")
        .expect("session");
    stored.session.sandbox = Some(ah_config_types::sandbox::SandboxConfig {
        allow_network: Some(false),
        ..Default::default()
    });
    daemon
        .state
        .session_store
        .update_session(&session_id, &stored)
        .await
        .expect("update");

    let changed_at = tokio::time::Instant::now();
    loop {
        let (cancelled, ended) = {
            let calls = daemon.hosts.calls.lock().unwrap();
            (calls.cancelled, calls.ended.contains(&session_id))
        };
        if cancelled == 1 && ended {
            break;
        }
        log.check(
            changed_at.elapsed() < Duration::from_secs(10),
            format!("the run (cancelled={cancelled}) and the instance (ended={ended}) must stop"),
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let text = tokio::time::timeout(Duration::from_secs(10), running.text())
        .await
        .expect("the stream ends")
        .unwrap_or_default();
    log.check(
        text.contains("\"error\""),
        "the run's stream ends with an error",
    );
}

/// Issue 2026-11-14 (instances outlive the session): a run whose session
/// ends while its connection stays open is stopped promptly (the route
/// watches the session, not only the call's start), and the instances an
/// ended session kept are stopped by the daemon's reaper.
#[tokio::test]
async fn an_ended_session_stops_its_runs_and_its_kept_instances() {
    let log = TestLog::new("an_ended_session_stops_its_runs_and_its_kept_instances");
    let daemon = Daemon::start().await;
    let grant = format!("browser-profile:{GRANTED}");
    let (session_id, token) = daemon.session(&[&grant]).await;
    let created = reqwest::Client::new()
        .post(format!("{}/api/v1/browser-instances", daemon.session_base))
        .header("authorization", bearer(&token))
        .json(&json!({ "profile": GRANTED }))
        .send()
        .await
        .expect("instance");
    log.check(
        created.status().is_success(),
        "the session keeps an instance",
    );
    let response = reqwest::Client::new()
        .post(format!("{}/api/v1/browser-runs", daemon.session_base))
        .header("authorization", bearer(&token))
        .json(&json!({ "profile": GRANTED, "script": "wait", "timeout_ms": 600000 }))
        .send()
        .await
        .expect("run");
    log.check(response.status().is_success(), "the run started");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while daemon.hosts.calls.lock().unwrap().runs.is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the run never reached the host"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The session ends; its connection stays open (`response` is held).
    let ended_at = tokio::time::Instant::now();
    daemon.end_session(&session_id).await;
    while daemon.hosts.calls.lock().unwrap().cancelled == 0 {
        log.check(
            ended_at.elapsed() < Duration::from_secs(5),
            "the run went on after its session ended, with its connection open",
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    log.line(format!(
        "run stopped {:?} after the session ended",
        ended_at.elapsed()
    ));
    let text = tokio::time::timeout(Duration::from_secs(10), response.text())
        .await
        .expect("the stream ends")
        .unwrap_or_default();
    log.line(format!("stream: {text}"));
    log.check(
        text.contains("\"error\""),
        "the run's stream ends with an error",
    );
    while !daemon.hosts.calls.lock().unwrap().ended.contains(&session_id) {
        log.check(
            ended_at.elapsed() < Duration::from_secs(15),
            "the ended session's kept instance was never stopped",
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    log.check(
        daemon.hosts.calls.lock().unwrap().kept.is_empty(),
        "the reaper forgets an ended session",
    );
}

/// Issue 2026-11-14 (direct launches): a direct launch's browser session
/// (`ah_rest_server::direct_sessions`) is a live session for its token while
/// its lease lives, carries the launch's network, is granted only the
/// browser profiles the configuration offers, cannot take over a stored
/// session's id, and ends with its lease: its token is refused and its
/// running run stopped.
#[tokio::test]
async fn a_direct_launchs_browser_session_lives_as_long_as_its_lease() {
    let log = TestLog::new("a_direct_launchs_browser_session_lives_as_long_as_its_lease");
    let daemon = Daemon::start().await;
    let url = ah_rest_server::data_auth::session_listener_url(
        daemon.session_base.trim_start_matches("http://").parse().expect("addr"),
    );
    let sessions = Arc::clone(&daemon.state.direct_sessions);
    let grant = format!("browser-profile:{GRANTED}");
    let unoffered = format!("browser-profile:{UNOFFERED}");
    // Refused: no offered profile, a source that is not a browser profile,
    // and a stored session's id.
    for (label, sources, id) in [
        ("unoffered", vec![unoffered.clone()], String::new()),
        (
            "not a browser profile",
            vec!["llm-chat-history".to_string()],
            String::new(),
        ),
        (
            "a stored session",
            vec![grant.clone()],
            daemon.session(&[]).await.0,
        ),
    ] {
        let started = sessions.start(&daemon.state, &url, &id, &sources, true).await;
        log.line(format!("{label}: {:?}", started.as_ref().err()));
        log.check(started.is_err(), format!("{label} is refused"));
    }
    let started = sessions
        .start(
            &daemon.state,
            &url,
            "",
            &[grant.clone(), unoffered.clone()],
            false,
        )
        .await
        .expect("a direct session");
    let env: HashMap<_, _> = started.env.iter().cloned().collect();
    log.check(
        env.get("AH_DAEMON_SESSION_URL") == Some(&url)
            && env.get("AH_SESSION_ID") == Some(&started.session_id)
            && env.get("AH_DATA_SOURCE_GRANT").map(String::as_str)
                == Some(format!("[\"{grant}\"]").as_str()),
        format!(
            "the agent's environment: {:?}",
            env.keys().collect::<Vec<_>>()
        ),
    );
    let token = env["AH_SESSION_TOKEN"].clone();
    // Its launch had no network: its browser has none.
    let (status, text) = call(
        &daemon,
        false,
        reqwest::Method::POST,
        "/api/v1/browser-instances",
        Some(&bearer(&token)),
        Some(json!({ "profile": GRANTED })),
    )
    .await;
    log.check(
        status == reqwest::StatusCode::FORBIDDEN,
        format!("an offline direct session drives no browser: {status} {text}"),
    );
    drop(started);
    let started = sessions
        .start(&daemon.state, &url, "", std::slice::from_ref(&grant), true)
        .await
        .expect("a direct session with network");
    let token = started
        .env
        .iter()
        .find(|(key, _)| key == "AH_SESSION_TOKEN")
        .map(|(_, value)| value.clone())
        .expect("token");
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
    // The launcher's connection closes: the lease goes.
    let ended_at = tokio::time::Instant::now();
    drop(started);
    while daemon.hosts.calls.lock().unwrap().cancelled == 0 {
        log.check(
            ended_at.elapsed() < Duration::from_secs(5),
            "the direct session's run went on after its lease ended",
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(response);
    let (status, _) = call(
        &daemon,
        false,
        reqwest::Method::GET,
        "/api/v1/browser-instances",
        Some(&bearer(&token)),
        None,
    )
    .await;
    log.check(
        status == reqwest::StatusCode::UNAUTHORIZED,
        format!("an ended direct session's token is refused: {status}"),
    );
}
