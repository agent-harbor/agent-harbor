// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configurable Egress (Domain) Broker — REST integration (EG1).
//!
//! Drives the real REST domain-approval handlers end-to-end over HTTP, mirroring
//! the sudo REST integration test (`sudo_broker_rest.rs`):
//!
//! - `verify_domain_approvals_rest_list_and_resolve`: a pending
//!   `DomainApprovalRequest` parked on the egress broker's
//!   `PendingRegistry<DomainApprovalRequest>` is fetched via
//!   `GET /api/v1/sessions/{id}/domain-approvals`, resolved via
//!   `POST .../{rid}/decision`, and the parked broker invocation unblocks with the
//!   posted decision (no credential — a domain grant needs none). 404s cover the
//!   unknown-id and unarmed-session cases.
//!
//! @tag ah-rest-server integration domain egress

use std::collections::HashMap;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_egress_broker::{
    ApprovalDecider, Decision, DomainApprovalRequest, PeerIdentity, PendingRegistry, PolicyScope,
};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, mock_dependencies::MockServerDependencies, state::AppState,
};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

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
/// its `AppState` so the test can reach the in-process domain-approval bridge.
async fn spawn_server() -> RunningServer {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        enable_cors: true,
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

/// Build a minimal `CreateTaskRequest`. Mirrors the shape used by the other REST
/// integration tests so the request deserializes cleanly through the real
/// handler. The egress broker is armed at the bridge level (below) rather than
/// via a request field.
fn task_request(prompt: &str) -> CreateTaskRequest {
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
        sudo: None,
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

fn sample_pending(id: u64, session_id: &str) -> DomainApprovalRequest {
    DomainApprovalRequest {
        id,
        session_id: session_id.to_string(),
        requester: PeerIdentity {
            uid: Some(1000),
            gid: Some(1000),
            sid: None,
        },
        host: "api.example.com".to_string(),
        reason: Some("fetch the SDK the task needs".to_string()),
        cwd: "/work".to_string(),
    }
}

async fn list_approvals(client: &Client, base_url: &str, session_id: &str) -> Value {
    client
        .get(format!(
            "{base_url}/api/v1/sessions/{session_id}/domain-approvals"
        ))
        .send()
        .await
        .expect("GET domain-approvals")
        .error_for_status()
        .expect("domain-approvals status")
        .json()
        .await
        .expect("list JSON")
}

/// A pending domain approval is resolvable via the REST decision endpoint: a
/// blocking `PendingRegistry::decide` (the egress broker escalating a
/// not-yet-allowlisted host) is fetched via the list endpoint, a decision is
/// POSTed, and the parked invocation unblocks with the posted decision. Unknown
/// id and unarmed session both 404.
#[tokio::test]
async fn verify_domain_approvals_rest_list_and_resolve() {
    let server = spawn_server().await;
    let rest = RestClient::from_url(&server.base_url, AuthConfig::default()).expect("rest client");
    let http = Client::builder().no_proxy().timeout(Duration::from_secs(10)).build().unwrap();

    // Create a real, tenant-owned session via the task endpoint (so the
    // domain-approval endpoints pass the tenant-ownership check).
    let task = rest
        .create_task(&task_request("dynamic domain task"))
        .await
        .expect("create task");
    let session_id = task.session_ids.first().expect("session id").clone();

    // Before any broker is armed, the endpoint is still reachable and reports an
    // empty list (200) so a polling client need not special-case the disarmed
    // state.
    assert!(!server.state.domain_approvals.is_armed(&session_id));
    let listed = list_approvals(&http, &server.base_url, &session_id).await;
    assert_eq!(listed["items"].as_array().map(|a| a.len()), Some(0));

    // A decision against an unarmed session is a 404.
    let decision_url = format!(
        "{}/api/v1/sessions/{}/domain-approvals/1/decision",
        server.base_url, session_id
    );
    let unarmed = http
        .post(&decision_url)
        .json(&json!({ "decision": { "action": "allow" } }))
        .send()
        .await
        .expect("POST decision unarmed");
    assert_eq!(unarmed.status().as_u16(), 404);

    // Register a broker PendingRegistry for the session (the launch path's
    // in-process seam) and park a blocking decide() on it — simulating the egress
    // broker escalating a not-yet-allowlisted host and BLOCKING for approval.
    let registry: PendingRegistry<DomainApprovalRequest> = PendingRegistry::new();
    server.state.domain_approvals.register(session_id.clone(), registry.clone());

    let req = sample_pending(1, &session_id);
    let reg_for_thread = registry.clone();
    let decide_handle = std::thread::spawn(move || reg_for_thread.decide(&req));

    // Poll the list endpoint until the pending request surfaces.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let pending = loop {
        let listed = list_approvals(&http, &server.base_url, &session_id).await;
        let items = listed["items"].as_array().cloned().unwrap_or_default();
        if !items.is_empty() {
            break items;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "pending domain approval never surfaced via REST"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["id"].as_u64(), Some(1));
    assert_eq!(pending[0]["host"].as_str(), Some("api.example.com"));
    // A domain approval carries no `command`/`runAs`/`armed` fields.
    assert!(pending[0].get("command").is_none());
    assert!(pending[0].get("armed").is_none());

    // POST a decision: AllowPersist{Session}. No credential is sent (a domain
    // grant needs none).
    let resolve_resp: Value = http
        .post(&decision_url)
        .json(&json!({ "decision": { "action": "allow-persist", "scope": "session" } }))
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
        outcome.credential, None,
        "a domain grant carries no credential"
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
    server.state.domain_approvals.unregister(&session_id);
    let no_broker = http
        .post(&decision_url)
        .json(&json!({ "decision": { "action": "deny" } }))
        .send()
        .await
        .expect("POST decision no-broker");
    assert_eq!(no_broker.status().as_u16(), 404);

    server.stop().await;
}
