// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Only the person decides an approval request or drives its surface, even on
//! the agent's own host (APR-AREQ6 of `specs/Interactive-Login-Requests.md`;
//! milestone AQ9 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! These run a real daemon on loopback, single-user, with REST authentication
//! off (the local default), and call it over HTTP as a process of the same user
//! would: the real middleware, handlers, store and noVNC proxy. The person's
//! UI credential is minted as the control socket mints it
//! (`UiAuth::mint`), and the operating system's prompt is the stand-in of
//! `common/person_presence.rs`, scripted per test: the real prompt
//! (LocalAuthentication, Windows Hello, polkit) needs a person. The noVNC
//! upstream is a loopback HTTP double; no compositor runs. Counterparties and
//! pages are synthetic.
//!
//! The browser half of APR-AREQ6 (a debugging pipe, never a port) is
//! `approval_surface_browser_has_no_debugging_port` in `approval_surfaces.rs`.
//!
//! @tag approval-requests
//! @tag integration
//! @spec specs/Interactive-Login-Requests.md

#![allow(clippy::disallowed_methods)]
// tests write diagnostics to their logs
// The approval surface listens on a Unix socket in a 0700 directory.
#![cfg(unix)]

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::login_surface::{LoginSurface, LoginSurfaceEntry};
use ah_domain_types::remote_view::{
    RemoteViewConfig, RemoteViewConnectionState, RemoteViewProvider, RemoteViewStatus,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_org_context::OrgContextAuthority2;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::sharing::WorkspaceRole;
use ah_rest_api_contract::{
    ApprovalAuditEvent, ApprovalCompletion, ApprovalRequest, ApprovalStep, ApprovalStepKind,
    ApprovalSurface, Capability, CapabilityLimits, CapabilityPolicyBody, CeilingEntry,
    CreateApprovalRequest, CreateCapabilityGrants, CreateTaskRequest, GrantSpec, LoginStatus,
    OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::data_auth::{UiAuth, UiCredentialKind};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::{Server, ServerConfig};
use ah_user_presence::PresenceOutcome;
use reqwest::StatusCode;
use serde_json::Value;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;
#[path = "common/person_presence.rs"]
mod person_presence;
use person_presence::ScriptedPresence;

// ---------------------------------------------------------------------------
// Harness

/// Sets an environment variable for the life of the guard.
struct EnvGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(key);
        // SAFETY: the tests that set it are serialized (`serial(env)`).
        unsafe { std::env::set_var(key, value) };
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        unsafe {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

struct Daemon {
    base: String,
    ui_auth: Arc<UiAuth>,
    session_id: String,
    handle: tokio::task::JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn make_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "acquire servers".into(),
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
        workspace_path: None,
        working_copy_mode: None,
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
            settings: HashMap::new(),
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

/// A single-user daemon with REST authentication off, whose operating-system
/// prompt is `presence`, and whose callers hold every approval category.
async fn start_daemon(presence: &Arc<ScriptedPresence>) -> Daemon {
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        ..ServerConfig::default()
    };
    assert!(
        config.api_key.is_none() && config.jwt_secret.is_none(),
        "the daemon runs with REST authentication off"
    );
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    state.person_credentials = presence.credentials();
    state.grantee_resolver = Arc::new(StubGranteeResolver::with(
        WorkspaceRole::Operator,
        OrgContextAuthority2 {
            workspace_role: WorkspaceRole::Operator,
            authenticated: true,
            bound_identity: true,
            grants: [
                RequestCategory::OrgChange,
                RequestCategory::PublicationApprove,
                RequestCategory::SpendApprove,
            ]
            .into_iter()
            .collect::<BTreeSet<_>>(),
            wildcard: false,
            spend_envelope: None,
        },
    ));
    let session_id = state
        .session_store
        .create_session(&make_task_request())
        .await
        .expect("create session")
        .pop()
        .expect("session id");
    let ui_auth = Arc::clone(&state.ui_auth);
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let http = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = http.get(format!("{base}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the daemon did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Daemon {
        base,
        ui_auth,
        session_id,
        handle,
        _temp: temp,
    }
}

impl Daemon {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// A UI credential of the person: the desktop app's token.
    fn ui_token(&self) -> String {
        self.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint the UI token")
    }

    /// Raise a request for a payment step, with a surface when `surface` says.
    async fn raise(&self, surface: Option<ApprovalSurface>) -> ApprovalRequest {
        let body = CreateApprovalRequest {
            category: "spend.approve".into(),
            step: ApprovalStep {
                kind: ApprovalStepKind::Payment,
                summary: "Pay Example Hosting 42.00 USD".into(),
                counterparty: Some("Example Hosting".into()),
                template: None,
                template_fields: None,
                rendered_from_template: false,
                text: None,
                details: vec![],
                site: None,
                amount_minor: Some(4_200),
                currency: Some("USD".into()),
            },
            evidence: vec![],
            expires_at: (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339(),
            session_id: None,
            task_id: None,
            surface,
        };
        let response = client()
            .post(self.url("/api/v1/approval-requests"))
            .json(&body)
            .send()
            .await
            .expect("raise");
        let status = response.status();
        let text = response.text().await.expect("body");
        assert!(status.is_success(), "raise: {status} {text}");
        serde_json::from_str(&text).expect("an approval request")
    }

    async fn request(&self, id: &str) -> ApprovalRequest {
        client()
            .get(self.url(&format!("/api/v1/approval-requests/{id}")))
            .send()
            .await
            .expect("get")
            .json()
            .await
            .expect("an approval request")
    }

    /// Approve request `id`, with `token` as the UI credential if any.
    async fn approve(&self, id: &str, token: Option<&str>) -> (StatusCode, String) {
        let mut request = client()
            .post(self.url(&format!("/api/v1/approval-requests/{id}/decision")))
            .json(&serde_json::json!({ "decision": "approve" }));
        if let Some(token) = token {
            request = request.header("Authorization", format!("AhUiToken {token}"));
        }
        let response = request.send().await.expect("decide");
        (response.status(), response.text().await.expect("body"))
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

fn refusals(request: &ApprovalRequest) -> Vec<String> {
    request
        .audit
        .iter()
        .filter(|entry| entry.event == ApprovalAuditEvent::Refused)
        .map(|entry| entry.detail.clone().unwrap_or_default())
        .collect()
}

// ---------------------------------------------------------------------------
// The decision route

#[tokio::test]
async fn approval_decision_refused_without_person_credential_on_local_server() {
    let mut log = FailureLog::new(
        "approval-person-credential",
        "decision-refused-without-person-credential",
    );
    let presence = ScriptedPresence::confirming();
    let daemon = start_daemon(&presence).await;
    let request = daemon.raise(None).await;
    let id = request.id.clone();

    // A process of the same user that reaches the loopback port with no
    // credential at all: the server cannot tell it from the person by the
    // credential, so it is refused, audited, and nobody is prompted.
    let (status, body) = daemon.approve(&id, None).await;
    log.record(format_args!("no credential: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body.contains("APR-AREQ6"),
        "the refusal names APR-AREQ6: {body}"
    );
    assert_eq!(
        presence.prompts(),
        0,
        "no prompt for a caller without a UI credential"
    );
    let after = daemon.request(&id).await;
    assert_eq!(after.status, LoginStatus::Pending);
    assert!(
        refusals(&after).iter().any(|r| r.contains("APR-AREQ6")),
        "the attempt is audited: {:?}",
        after.audit
    );

    // A forged or stale UI credential is no credential.
    let (status, body) = daemon.approve(&id, Some("not-a-minted-token")).await;
    log.record(format_args!("forged credential: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(presence.prompts(), 0);

    // The person's UI credential without the person: the operating system's
    // prompt is declined, so nothing is decided, and that is audited too.
    let token = daemon.ui_token();
    presence.then(PresenceOutcome::Declined("the person cancelled".into()));
    let (status, body) = daemon.approve(&id, Some(&token)).await;
    log.record(format_args!("declined prompt: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("APR-AREQ6"), "{body}");
    assert_eq!(presence.prompts(), 1);
    let after = daemon.request(&id).await;
    assert_eq!(after.status, LoginStatus::Pending);
    assert!(
        refusals(&after).iter().any(|r| r.contains("did not confirm")),
        "{:?}",
        after.audit
    );
    assert!(
        presence.reasons()[0].contains(&format!("approval request {id}")),
        "the prompt names the request: {:?}",
        presence.reasons()
    );

    // With the person credential, the decision goes through.
    let (status, body) = daemon.approve(&id, Some(&token)).await;
    log.record(format_args!("confirmed: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(presence.prompts(), 2);
    let decided = daemon.request(&id).await;
    assert_eq!(decided.status, LoginStatus::Completed);
    assert_eq!(
        decided.audit.iter().filter(|e| e.event == ApprovalAuditEvent::Approved).count(),
        1
    );

    // The confirmation was bound to that request: another one asks again.
    let other = daemon.raise(None).await;
    let (status, body) = daemon.approve(&other.id, Some(&token)).await;
    log.record(format_args!("another request: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        presence.prompts(),
        3,
        "each request is confirmed on its own"
    );
}

// ---------------------------------------------------------------------------
// The noVNC proxy

/// A stand-in for the surface's noVNC server: answers every request with a
/// page naming the path, and counts what it received. It listens where the
/// real one does, on the request's private Unix socket ([`Self::start`]), or,
/// to show that such an upstream is refused, on a loopback TCP port
/// ([`Self::start_tcp`]).
struct FakeNoVnc {
    endpoint: String,
    received: Arc<Mutex<Vec<String>>>,
}

/// Answer one HTTP request on `stream` with the stand-in page.
fn serve_page<S: std::io::Read + std::io::Write>(
    mut stream: S,
    reader: impl std::io::Read,
    seen: &Mutex<Vec<String>>,
) {
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    seen.lock().unwrap().push(line.trim().to_string());
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
            break;
        }
    }
    let body = "<!doctype html><title>noVNC</title><body>remote view</body>";
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

impl FakeNoVnc {
    /// Listen on the Unix socket `socket`.
    fn start(socket: &std::path::Path) -> Self {
        let _ = std::fs::remove_file(socket);
        let listener = std::os::unix::net::UnixListener::bind(socket).expect("bind the socket");
        let received = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&received);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let reader = stream.try_clone().expect("clone");
                serve_page(stream, reader, &seen);
            }
        });
        Self {
            endpoint: format!("unix:{}", socket.display()),
            received,
        }
    }

    /// Listen on a loopback TCP port.
    fn start_tcp() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let received = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&received);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let reader = stream.try_clone().expect("clone");
                serve_page(stream, reader, &seen);
            }
        });
        Self {
            endpoint: format!("127.0.0.1:{port}"),
            received,
        }
    }

    fn received(&self) -> usize {
        self.received.lock().unwrap().len()
    }
}

/// The private socket directory of request `id`'s surface, as the daemon
/// prepares it when it provisions the surface, and its noVNC socket.
fn private_novnc_socket(id: &str) -> std::path::PathBuf {
    ah_domain_types::login_surface::prepare_approval_surface_socket_dir(id)
        .expect("the surface's private socket directory");
    ah_domain_types::login_surface::approval_surface_novnc_socket(id).expect("the noVNC socket")
}

/// A live process standing in for the surface's display host: the registry
/// entry names it, and the reap that follows a decision signals it (it must not
/// be the test process, whose daemon would take the signal). Killed on drop.
struct HostProcess(std::process::Child);

impl HostProcess {
    fn start() -> Self {
        Self(
            std::process::Command::new("sleep")
                .arg("600")
                .spawn()
                .expect("start a stand-in host process"),
        )
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Register request `id`'s surface in the surface registry, as the
/// login-session does, with `novnc` (the fake noVNC server's endpoint) as its
/// upstream and `host` as its live host process.
fn register_surface(registry: &std::path::Path, id: &str, novnc: &str, host: &HostProcess) {
    let live = host.0.id();
    let entry = LoginSurfaceEntry {
        request_id: id.to_string(),
        owner: None,
        surface: LoginSurface::remote_view(id, "approval"),
        config: Some(RemoteViewConfig {
            provider: RemoteViewProvider::Wayvnc,
            server_endpoint: novnc.replace("novnc.sock", "vnc.sock"),
            host_id: format!("login-{id}"),
            access_token: None,
            web_client_url: Some(novnc.to_string()),
        }),
        status: Some(RemoteViewStatus {
            provider: RemoteViewProvider::Wayvnc,
            state: RemoteViewConnectionState::Connected,
            viewer_count: 0,
            host_pid: Some(live),
        }),
        pids: vec![live],
    };
    std::fs::write(
        registry.join(format!("login-surface-{id}.json")),
        serde_json::to_string(&entry).unwrap(),
    )
    .expect("write the surface entry");
}

#[tokio::test]
#[serial_test::serial(env, login_surface_registry)]
async fn novnc_proxy_refuses_agent_for_approval_surface() {
    let mut log = FailureLog::new(
        "approval-person-credential",
        "novnc-proxy-refuses-agent-for-approval-surface",
    );
    let registry = tempfile::tempdir().expect("registry");
    let _env = EnvGuard::set("AH_LOGIN_SURFACE_REGISTRY_DIR", registry.path());
    let sockets = tempfile::tempdir().expect("sockets");
    let _sockets_env = EnvGuard::set(
        ah_domain_types::login_surface::APPROVAL_SURFACE_SOCKET_DIR_ENV,
        sockets.path(),
    );
    let presence = ScriptedPresence::confirming();
    let daemon = start_daemon(&presence).await;
    let host = HostProcess::start();
    let request = daemon
        .raise(Some(ApprovalSurface {
            url: "https://checkout.example.test/pay".into(),
            completion: ApprovalCompletion::PersonConfirms,
            payment_method: None,
        }))
        .await;
    let id = request.id.clone();
    let novnc = FakeNoVnc::start(&private_novnc_socket(&id));
    register_surface(registry.path(), &id, &novnc.endpoint, &host);
    let page = daemon.url(&format!("/novnc/{id}/vnc.html"));

    // The tenant id every loopback caller of a local daemon has is not enough:
    // no credential, a forged one, or an agent's SDK-shaped one is refused, and
    // nothing reaches the surface.
    for (what, authorization) in [
        ("no credential", None),
        (
            "a forged UI token",
            Some("AhUiToken not-a-minted-token".to_string()),
        ),
        ("an SDK token", Some("AhSdkToken agent-token".to_string())),
    ] {
        let mut call = client().get(&page);
        if let Some(value) = &authorization {
            call = call.header("Authorization", value);
        }
        let response = call.send().await.expect("proxy");
        log.record(format_args!("{what}: {}", response.status()));
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{what}");
    }
    // The VNC WebSocket is refused the same way.
    let ws = format!(
        "ws://{}/novnc/{id}/websockify",
        daemon.base.trim_start_matches("http://")
    );
    let refused = tokio_tungstenite::connect_async(&ws).await;
    log.record(format_args!("websocket without a credential: {refused:?}"));
    match refused {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status().as_u16(), 403)
        }
        other => panic!("the WebSocket must be refused with 403: {other:?}"),
    }

    // The person's UI credential before the person confirmed this request.
    let token = daemon.ui_token();
    let response = client()
        .get(&page)
        .header("Authorization", format!("AhUiToken {token}"))
        .send()
        .await
        .expect("proxy");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    // The heartbeat never asks the operating system, and is refused without a
    // confirmation as well.
    let heartbeat = client()
        .post(daemon.url(&format!("/api/v1/approval-requests/{id}/surface/heartbeat")))
        .header("Authorization", format!("AhUiToken {token}"))
        .send()
        .await
        .expect("heartbeat");
    assert_eq!(heartbeat.status(), StatusCode::FORBIDDEN);
    assert_eq!(presence.prompts(), 0);
    assert_eq!(novnc.received(), 0, "nothing reached the surface");

    // The person opens the surface: the handle asks the operating system, and
    // the confirmation is bound to this request and this UI credential.
    let handle = client()
        .get(daemon.url(&format!("/api/v1/approval-requests/{id}/surface")))
        .header("Authorization", format!("AhUiToken {token}"))
        .send()
        .await
        .expect("handle");
    let status = handle.status();
    let handle: Value = handle.json().await.unwrap_or(Value::Null);
    log.record(format_args!("handle: {status} {handle}"));
    assert_eq!(status, StatusCode::OK, "{handle}");
    assert_eq!(presence.prompts(), 1);
    let response = client()
        .get(&page)
        .header("Authorization", format!("AhUiToken {token}"))
        .send()
        .await
        .expect("proxy");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.text().await.unwrap().contains("remote view"));
    assert_eq!(novnc.received(), 1);
    let heartbeat = client()
        .post(daemon.url(&format!("/api/v1/approval-requests/{id}/surface/heartbeat")))
        .header("Authorization", format!("AhUiToken {token}"))
        .send()
        .await
        .expect("heartbeat");
    assert_eq!(heartbeat.status(), StatusCode::NO_CONTENT);

    // Another UI credential, or the request's id alone, still gets nothing.
    let other = daemon.ui_token();
    let response = client()
        .get(&page)
        .header("Authorization", format!("AhUiToken {other}"))
        .send()
        .await
        .expect("proxy");
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "bound to the UI credential"
    );
    let response = client().get(&page).send().await.expect("proxy");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(novnc.received(), 1);

    // Once the person decided, the confirmation is gone with the request.
    let (status, body) = daemon.approve(&id, Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    register_surface(registry.path(), &id, &novnc.endpoint, &host);
    let response = client()
        .get(&page)
        .header("Authorization", format!("AhUiToken {token}"))
        .send()
        .await
        .expect("proxy");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

/// A stand-in for the noVNC bridge's VNC WebSocket on the Unix socket
/// `socket`: accepts one WebSocket and answers its first binary message with
/// `RFB 003.008` followed by that message, as a relay to a VNC server would.
async fn fake_vnc_websocket(socket: std::path::PathBuf) -> tokio::task::JoinHandle<Vec<u8>> {
    use futures::{SinkExt, StreamExt};
    let _ = std::fs::remove_file(&socket);
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind the socket");
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut ws = tokio_tungstenite::accept_async(stream).await.expect("handshake");
        while let Some(Ok(message)) = ws.next().await {
            if let tokio_tungstenite::tungstenite::Message::Binary(bytes) = message {
                let mut reply = b"RFB 003.008 ".to_vec();
                reply.extend_from_slice(&bytes);
                ws.send(tokio_tungstenite::tungstenite::Message::Binary(reply))
                    .await
                    .expect("reply");
                return bytes;
            }
        }
        Vec::new()
    })
}

/// APR-AREQ6, behind the proxy: the surface's VNC server and noVNC bridge
/// listen only on Unix sockets in the request's owner-only directory, so no
/// loopback port reaches the page around the person credential. The proxy
/// forwards an approval surface to that socket alone: an entry naming a
/// loopback port, or a socket anywhere else, or a directory opened to other
/// users, gets nothing, even with the person credential.
#[tokio::test]
#[serial_test::serial(env, login_surface_registry)]
async fn approval_surface_remote_view_is_reachable_only_through_the_credentialed_proxy() {
    use futures::{SinkExt, StreamExt};
    use std::os::unix::fs::PermissionsExt;
    let mut log = FailureLog::new(
        "approval-person-credential",
        "remote-view-reachable-only-through-the-credentialed-proxy",
    );
    let registry = tempfile::tempdir().expect("registry");
    let _env = EnvGuard::set("AH_LOGIN_SURFACE_REGISTRY_DIR", registry.path());
    let sockets = tempfile::tempdir().expect("sockets");
    let _sockets_env = EnvGuard::set(
        ah_domain_types::login_surface::APPROVAL_SURFACE_SOCKET_DIR_ENV,
        sockets.path(),
    );
    let presence = ScriptedPresence::confirming();
    let daemon = start_daemon(&presence).await;
    let host = HostProcess::start();
    let request = daemon
        .raise(Some(ApprovalSurface {
            url: "https://checkout.example.test/pay".into(),
            completion: ApprovalCompletion::PersonConfirms,
            payment_method: None,
        }))
        .await;
    let id = request.id.clone();
    let socket = private_novnc_socket(&id);
    let dir = socket.parent().expect("the socket's directory").to_path_buf();
    let mode = std::fs::metadata(&dir).expect("the directory").permissions().mode();
    log.record(format_args!("socket directory {}: {mode:o}", dir.display()));
    assert_eq!(
        mode & 0o777,
        0o700,
        "the socket directory is the user's alone"
    );

    // The person, confirmed for this request.
    let token = daemon.ui_token();
    let handle = client()
        .get(daemon.url(&format!("/api/v1/approval-requests/{id}/surface")))
        .header("Authorization", format!("AhUiToken {token}"))
        .send()
        .await
        .expect("handle");
    assert_eq!(handle.status(), StatusCode::OK);
    let page = daemon.url(&format!("/novnc/{id}/vnc.html"));
    let get_page =
        || client().get(&page).header("Authorization", format!("AhUiToken {token}")).send();

    // A noVNC server on a loopback port is never the upstream of an approval
    // surface, even for the person.
    let tcp = FakeNoVnc::start_tcp();
    register_surface(registry.path(), &id, &tcp.endpoint, &host);
    let response = get_page().await.expect("proxy");
    log.record(format_args!("tcp upstream: {}", response.status()));
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        tcp.received(),
        0,
        "nothing was forwarded to a loopback port"
    );

    // Nor a socket outside the request's private directory.
    let elsewhere = tempfile::tempdir().expect("elsewhere");
    let stray = FakeNoVnc::start(&elsewhere.path().join("novnc.sock"));
    register_surface(registry.path(), &id, &stray.endpoint, &host);
    let response = get_page().await.expect("proxy");
    log.record(format_args!("stray socket: {}", response.status()));
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(stray.received(), 0);

    // The request's own socket: the page and the VNC WebSocket reach it.
    let novnc = FakeNoVnc::start(&socket);
    register_surface(registry.path(), &id, &novnc.endpoint, &host);
    let response = get_page().await.expect("proxy");
    log.record(format_args!("private socket: {}", response.status()));
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.text().await.unwrap().contains("remote view"));
    assert_eq!(novnc.received(), 1);

    drop(novnc);
    let vnc = fake_vnc_websocket(socket.clone()).await;
    let mut upgrade =
        tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(format!(
            "ws://{}/novnc/{id}/websockify",
            daemon.base.trim_start_matches("http://")
        ))
        .expect("request");
    upgrade.headers_mut().insert(
        "Authorization",
        format!("AhUiToken {token}").parse().expect("header"),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(upgrade).await.expect("the VNC WebSocket");
    ws.send(tokio_tungstenite::tungstenite::Message::Binary(
        b"hello".to_vec(),
    ))
    .await
    .expect("send");
    let reply = tokio::time::timeout(Duration::from_secs(10), ws.next())
        .await
        .expect("a reply in time")
        .expect("a frame")
        .expect("a message");
    log.record(format_args!("websocket reply: {reply:?}"));
    assert_eq!(
        reply,
        tokio_tungstenite::tungstenite::Message::Binary(b"RFB 003.008 hello".to_vec())
    );
    assert_eq!(vnc.await.expect("the stand-in"), b"hello");

    // A directory opened to other users is no longer private: refused.
    let novnc = FakeNoVnc::start(&socket);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let response = get_page().await.expect("proxy");
    log.record(format_args!("opened directory: {}", response.status()));
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(novnc.received(), 0);
}

// ---------------------------------------------------------------------------
// The payment capability

fn pay_spec() -> GrantSpec {
    GrantSpec {
        capability: Capability::Pay,
        limits: CapabilityLimits::default(),
        cancel_window_seconds: Some(600),
        expires_at: None,
        duration_seconds: Some(3600),
        deny: false,
    }
}

fn ceiling(capability: Capability) -> CeilingEntry {
    CeilingEntry {
        capability,
        limits: CapabilityLimits::default(),
        min_cancel_window_seconds: None,
        max_duration_seconds: None,
    }
}

/// Set the workspace policy as the person, with a UI credential.
async fn put_policy(daemon: &Daemon, body: &CapabilityPolicyBody) -> (StatusCode, String) {
    put_policy_with(daemon, body, Some(&daemon.ui_token())).await
}

/// Set the workspace policy, with `token` as the UI credential if any.
async fn put_policy_with(
    daemon: &Daemon,
    body: &CapabilityPolicyBody,
    token: Option<&str>,
) -> (StatusCode, String) {
    let mut request = client().put(daemon.url("/api/v1/capability-policy/workspace")).json(body);
    if let Some(token) = token {
        request = request.header("Authorization", format!("AhUiToken {token}"));
    }
    let response = request.send().await.expect("policy");
    (response.status(), response.text().await.expect("body"))
}

/// Grant the daemon's session `grants` as the person, with a UI credential.
async fn grant(daemon: &Daemon, grants: Vec<GrantSpec>) -> (StatusCode, String) {
    grant_with(daemon, grants, Some(&daemon.ui_token())).await
}

/// Grant the daemon's session `grants`, with `token` as the UI credential if
/// any.
async fn grant_with(
    daemon: &Daemon,
    grants: Vec<GrantSpec>,
    token: Option<&str>,
) -> (StatusCode, String) {
    let mut request =
        client()
            .post(daemon.url("/api/v1/capability-grants"))
            .json(&CreateCapabilityGrants {
                session_id: daemon.session_id.clone(),
                profile: None,
                grants,
            });
    if let Some(token) = token {
        request = request.header("Authorization", format!("AhUiToken {token}"));
    }
    let response = request.send().await.expect("grant");
    (response.status(), response.text().await.expect("body"))
}

#[tokio::test]
async fn payment_capability_refused_without_aprareq6() {
    let mut log = FailureLog::new(
        "approval-person-credential",
        "payment-capability-refused-without-aprareq6",
    );
    // A host that cannot confirm the person through its operating system
    // (Linux without the polkit action, for one).
    let daemon = start_daemon(&ScriptedPresence::unavailable()).await;
    let ceilings = CapabilityPolicyBody {
        ceiling: vec![ceiling(Capability::Pay), ceiling(Capability::SolveCaptcha)],
        ..Default::default()
    };
    // A ceiling only caps: naming the payment capability there is allowed.
    let (status, body) = put_policy(&daemon, &ceilings).await;
    assert!(status.is_success(), "{status} {body}");

    let (status, body) = grant(&daemon, vec![pay_spec()]).await;
    log.record(format_args!("payment grant: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body.contains("APR-AREQ6"),
        "the refusal names APR-AREQ6: {body}"
    );
    assert!(body.contains("payment capability"), "{body}");

    // A default or a profile that pays would grant it all the same.
    for (what, policy) in [
        (
            "default",
            CapabilityPolicyBody {
                defaults: vec![pay_spec()],
                ..ceilings.clone()
            },
        ),
        (
            "profile",
            CapabilityPolicyBody {
                profiles: [("procurement".to_string(), vec![pay_spec()])].into_iter().collect(),
                ..ceilings.clone()
            },
        ),
    ] {
        let (status, body) = put_policy(&daemon, &policy).await;
        log.record(format_args!("payment {what}: {status} {body}"));
        assert_eq!(status, StatusCode::FORBIDDEN, "{what}: {body}");
        assert!(body.contains("APR-AREQ6"), "{what}: {body}");
    }

    // Other capabilities are still granted there.
    let captcha = GrantSpec {
        capability: Capability::SolveCaptcha,
        ..pay_spec()
    };
    let (status, body) = grant(&daemon, vec![captcha.clone()]).await;
    log.record(format_args!("captcha grant: {status} {body}"));
    assert!(status.is_success(), "{status} {body}");

    // Any grant, and any policy change, is the person's: a process of the
    // same user on the loopback port with no UI credential is refused, so it
    // cannot grant its own session what it would otherwise have to ask for.
    let (status, body) = grant_with(&daemon, vec![captcha], None).await;
    log.record(format_args!(
        "captcha grant without a UI credential: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("APR-AREQ6"), "{body}");
    let (status, body) = put_policy_with(&daemon, &ceilings, None).await;
    log.record(format_args!(
        "policy change without a UI credential: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("APR-AREQ6"), "{body}");

    // Where the operating system can confirm the person, the payment
    // capability is granted, but only by the person: a session holding it
    // pays a covered request with nobody deciding, so granting it is such a
    // decision. A process of the same user on the loopback port with no UI
    // credential is refused, and nobody is prompted.
    let presence = ScriptedPresence::confirming();
    let able = start_daemon(&presence).await;
    let (status, body) = put_policy(&able, &ceilings).await;
    assert!(status.is_success(), "{status} {body}");
    let (status, body) = grant_with(&able, vec![pay_spec()], None).await;
    log.record(format_args!(
        "payment grant without a UI credential where APR-AREQ6 holds: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("APR-AREQ6"), "{body}");
    assert_eq!(presence.prompts(), 0, "no prompt without a UI credential");
    // A default that pays would grant it to every new session the same way.
    let paying_default = CapabilityPolicyBody {
        defaults: vec![pay_spec()],
        ..ceilings.clone()
    };
    let (status, body) = put_policy_with(&able, &paying_default, None).await;
    log.record(format_args!(
        "payment default without a UI credential: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("APR-AREQ6"), "{body}");
    assert_eq!(presence.prompts(), 0);

    // The person's UI credential without the person: the prompt is declined.
    let token = able.ui_token();
    presence.then(PresenceOutcome::Declined("the person cancelled".into()));
    let (status, body) = grant_with(&able, vec![pay_spec()], Some(&token)).await;
    log.record(format_args!(
        "payment grant, prompt declined: {status} {body}"
    ));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("APR-AREQ6"), "{body}");
    assert_eq!(presence.prompts(), 1);

    // The person, confirmed by the operating system: granted, and asked
    // again for each grant.
    let (status, body) = grant_with(&able, vec![pay_spec()], Some(&token)).await;
    log.record(format_args!(
        "payment grant by the person where APR-AREQ6 holds: {status} {body}"
    ));
    assert!(status.is_success(), "{status} {body}");
    assert_eq!(presence.prompts(), 2);
    assert!(
        presence.reasons()[1].contains("payment capability"),
        "{:?}",
        presence.reasons()
    );
    let (status, body) = put_policy_with(&able, &paying_default, Some(&token)).await;
    log.record(format_args!(
        "payment default by the person: {status} {body}"
    ));
    assert!(status.is_success(), "{status} {body}");
    assert_eq!(presence.prompts(), 3);
}
