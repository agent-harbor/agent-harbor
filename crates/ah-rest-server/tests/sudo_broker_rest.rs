// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configurable Sudo Broker — REST integration (Sudo-Broker M6).
//!
//! Drives the real REST handlers end-to-end over HTTP:
//!
//! - `e2e_rest_launch_task_with_sudo_armed`: a task created via
//!   `POST /api/v1/tasks` with a `sudo` config launches with the broker armed —
//!   the session's persisted sandbox carries the effective `[sudo]` config and
//!   the session's `GET /api/v1/sessions/{id}/sudo-approvals` endpoint is live.
//! - `e2e_rest_resolve_sudo_approval`: a pending `SudoApprovalRequest` parked on
//!   the broker's `PendingRegistry` is fetched via the stream endpoint, resolved
//!   via the `POST .../{rid}/decision` endpoint, and the parked broker
//!   invocation unblocks with the posted decision (and transient credential).
//!
//! @tag ah-rest-server integration sudo

use std::collections::HashMap;
use std::time::Duration;

use ah_config_types::sandbox::SandboxConfig;
use ah_config_types::sudo::SudoConfig;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, mock_dependencies::MockServerDependencies, state::AppState,
};
use ah_sudo_broker::{
    ApprovalDecider, Decision, PeerIdentity, PendingRegistry, PolicyScope, SudoApprovalRequest,
};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

const OWNER_KEY: &str = "made-up-owner-key";

struct RunningServer {
    base_url: String,
    state: AppState,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

/// Spawn a single-user REST server on an ephemeral port and hand back a clone of
/// its `AppState` so the test can reach the in-process sudo-approval bridge.
async fn spawn_server() -> RunningServer {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        enable_cors: true,
        // Only a person who may publish a profile states sudo settings.
        api_key: Some(OWNER_KEY.to_string()),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let mut state = deps.into_state();
    state.config.bind_addr = "127.0.0.1:0".parse().expect("bind addr");

    let server = Server::with_state(state.config.clone(), state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;
    RunningServer {
        base_url,
        state,
        handle,
    }
}

/// A client that sends the owner's key.
fn http_client() -> Client {
    let mut headers = reqwest::header::HeaderMap::new();
    let key = format!("ApiKey {OWNER_KEY}").parse().expect("a header");
    headers.insert(reqwest::header::AUTHORIZATION, key);
    Client::builder()
        .no_proxy()
        .default_headers(headers)
        .timeout(Duration::from_secs(10))
        .build()
        .expect("a client")
}

async fn wait_for_health(base_url: &str) {
    let client = Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap();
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
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Build a minimal `CreateTaskRequest` with an optional `sudo` config. Mirrors
/// the shape used by the other REST integration tests so the request
/// deserializes cleanly through the real handler.
fn task_request(prompt: &str, sudo: Option<SudoConfig>) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: prompt.to_string(),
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
        sudo,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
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

/// Build a `CreateTaskRequest` whose sudo config is embedded under `sandbox.sudo`
/// (the alternate placement M6 also accepts).
fn task_request_sandbox_sudo(prompt: &str, sudo: SudoConfig) -> CreateTaskRequest {
    let mut req = task_request(prompt, None);
    req.sandbox = Some(SandboxConfig {
        sudo: Some(sudo),
        ..Default::default()
    });
    req
}

fn sample_pending(id: u64, session_id: &str) -> SudoApprovalRequest {
    SudoApprovalRequest {
        id,
        session_id: session_id.to_string(),
        requester: PeerIdentity {
            uid: Some(1000),
            gid: Some(1000),
            sid: None,
        },
        command: "systemctl restart docker".to_string(),
        reason: Some("docker daemon is dead; restart to collect logs".to_string()),
        cwd: "/work".to_string(),
        run_as: "root".to_string(),
        armed: false,
    }
}

async fn list_approvals(client: &Client, base_url: &str, session_id: &str) -> Value {
    client
        .get(format!(
            "{base_url}/api/v1/sessions/{session_id}/sudo-approvals"
        ))
        .send()
        .await
        .expect("GET sudo-approvals")
        .error_for_status()
        .expect("sudo-approvals status")
        .json()
        .await
        .expect("list JSON")
}

/// A task created via REST with a `sudo` config launches with the broker armed:
/// the persisted session carries the effective `[sudo]` config and the
/// per-session sudo-approval endpoint is live.
#[tokio::test]
async fn e2e_rest_launch_task_with_sudo_armed() {
    // The fake-sudo seam keeps any downstream broker work privilege-free.
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", "/bin/true") };

    let server = spawn_server().await;
    let rest = RestClient::from_url(&server.base_url, AuthConfig::with_api_key(OWNER_KEY))
        .expect("rest client");
    let http = http_client();

    // 1) A task WITHOUT sudo config: broker stays disarmed (no behavior change).
    let plain = rest
        .create_task(&task_request("plain task, no sudo", None))
        .await
        .expect("create plain task");
    let plain_session = plain.session_ids.first().expect("session id").clone();
    assert!(
        !server.state.sudo_approvals.is_armed(&plain_session),
        "no sudo config must leave the broker disarmed"
    );
    // The endpoint is still reachable and reports an empty list (200).
    let listed = list_approvals(&http, &server.base_url, &plain_session).await;
    assert_eq!(listed["items"].as_array().map(|a| a.len()), Some(0));

    // 2) A task WITH an armed top-level sudo config: broker arms; session carries config.
    let armed = rest
        .create_task(&task_request(
            "armed task",
            Some(SudoConfig {
                allow_dynamic: Some(true),
                allowed_commands: Some("apt-get *, npm i -g *".to_string()),
                run_as: Some("root".to_string()),
                ..Default::default()
            }),
        ))
        .await
        .expect("create armed task");
    let armed_session = armed.session_ids.first().expect("session id").clone();

    // The in-process bridge is armed for this session (REST endpoints reach the
    // broker's PendingRegistry seam).
    assert!(
        server.state.sudo_approvals.is_armed(&armed_session),
        "armed sudo config must arm the per-session broker bridge"
    );

    // The persisted session carries the effective sudo config (the armed-state
    // observable surfaced through the session resource + sandbox propagation).
    let session = rest.get_session(&armed_session).await.expect("get session");
    let sandbox = session.sandbox.as_ref().expect("session sandbox");
    let sudo = sandbox.sudo.as_ref().expect("session sandbox carries sudo config");
    assert_eq!(sudo.allow_dynamic, Some(true));
    assert_eq!(
        sudo.allowed_commands.as_deref(),
        Some("apt-get *, npm i -g *")
    );
    assert!(sudo.is_armed(), "session sudo config must be armed");

    // 3) The alternate placement (sandbox.sudo) also arms the broker.
    let nested = rest
        .create_task(&task_request_sandbox_sudo(
            "armed via sandbox.sudo",
            SudoConfig {
                allow_dynamic: Some(true),
                ..Default::default()
            },
        ))
        .await
        .expect("create nested-sudo task");
    let nested_session = nested.session_ids.first().expect("session id").clone();
    assert!(
        server.state.sudo_approvals.is_armed(&nested_session),
        "sandbox.sudo must also arm the broker bridge"
    );

    server.stop().await;
}

/// A pending sudo approval is resolvable via the REST decision endpoint: a
/// blocking `PendingRegistry::decide` (the broker escalating a non-allowlisted
/// command) is fetched via the stream endpoint, a decision is POSTed, and the
/// parked invocation unblocks with the posted decision + transient credential.
#[tokio::test]
async fn e2e_rest_resolve_sudo_approval() {
    let server = spawn_server().await;
    let rest = RestClient::from_url(&server.base_url, AuthConfig::with_api_key(OWNER_KEY))
        .expect("rest client");
    let http = http_client();

    // Create a real, tenant-owned session via the task endpoint (so the
    // sudo-approval endpoints pass the tenant-ownership check).
    let task = rest
        .create_task(&task_request(
            "dynamic sudo task",
            Some(SudoConfig {
                allow_dynamic: Some(true),
                ..Default::default()
            }),
        ))
        .await
        .expect("create task");
    let session_id = task.session_ids.first().expect("session id").clone();

    // Register a broker PendingRegistry for the session (the launch path's
    // in-process seam) and park a blocking decide() on it — simulating the
    // broker escalating a non-allowlisted command and BLOCKING for approval.
    let registry = PendingRegistry::new();
    server.state.sudo_approvals.register(session_id.clone(), registry.clone());

    let req = sample_pending(1, &session_id);
    let reg_for_thread = registry.clone();
    let decide_handle = std::thread::spawn(move || reg_for_thread.decide(&req));

    // Poll the stream endpoint until the pending request surfaces.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let pending = loop {
        let listed = list_approvals(&http, &server.base_url, &session_id).await;
        let items = listed["items"].as_array().cloned().unwrap_or_default();
        if !items.is_empty() {
            break items;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "pending sudo approval never surfaced via REST"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["id"].as_u64(), Some(1));
    assert_eq!(
        pending[0]["command"].as_str(),
        Some("systemctl restart docker")
    );
    assert_eq!(pending[0]["armed"].as_bool(), Some(false));

    // POST a decision: AllowPersist{Session} + a transient credential (which
    // must never be persisted/logged — it rides out-of-band to the broker).
    let decision_url = format!(
        "{}/api/v1/sessions/{}/sudo-approvals/1/decision",
        server.base_url, session_id
    );
    let resolve_resp: Value = http
        .post(&decision_url)
        .json(&json!({
            "decision": { "action": "allow-persist", "scope": "session" },
            "credential": "hunter2"
        }))
        .send()
        .await
        .expect("POST decision")
        .error_for_status()
        .expect("decision status")
        .json()
        .await
        .expect("decision JSON");
    assert_eq!(resolve_resp["id"].as_u64(), Some(1));
    assert_eq!(resolve_resp["resolved"].as_bool(), Some(true));

    // The parked broker decide() returns the posted outcome — proving
    // PendingRegistry::resolve was invoked and the request unblocked.
    let outcome = decide_handle.join().expect("decide thread").expect("decide outcome");
    assert_eq!(
        outcome.decision,
        Decision::AllowPersist {
            scope: PolicyScope::Session
        }
    );
    assert_eq!(
        outcome.credential.as_deref(),
        Some("hunter2"),
        "transient credential must reach the broker out-of-band"
    );

    // The request is no longer pending.
    let listed = list_approvals(&http, &server.base_url, &session_id).await;
    assert_eq!(listed["items"].as_array().map(|a| a.len()), Some(0));

    // Re-resolving the now-unknown id reports not-found (404).
    let second = http
        .post(&decision_url)
        .json(&json!({ "decision": { "action": "allow" } }))
        .send()
        .await
        .expect("POST decision again");
    assert_eq!(second.status().as_u16(), 404);

    // Resolving against a session with no armed broker is a 404 as well.
    server.state.sudo_approvals.unregister(&session_id);
    let no_broker = http
        .post(&decision_url)
        .json(&json!({ "decision": { "action": "deny" } }))
        .send()
        .await
        .expect("POST decision no-broker");
    assert_eq!(no_broker.status().as_u16(), 404);

    server.stop().await;
}
