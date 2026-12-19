// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! A sudo or egress gate that stops a command is an inbox item
//! (`specs/Inbox-Prioritization.md` § Inbox Items, `security_approval`;
//! `specs/REST-Service/API.md` § Inbox).
//!
//! - **A parked gate is listed.** A sudo request the broker parked for a
//!   person (`PendingRegistry::decide`) makes `GET /api/v1/inbox` list a
//!   `security_approval` item of the session, carrying
//!   `security {gate: "sudo", requestId, summary}` (the command) and the
//!   request's id as `requestId`. An egress (domain) request does the same
//!   with `gate: "egress"` and the domain as its summary.
//! - **A decided gate leaves.** The decision through the gate's own route
//!   (`POST /api/v1/sessions/{id}/sudo-approvals/{requestId}/decision`, or
//!   `…/domain-approvals/…`) takes the item out, and the parked command
//!   gets the decision.
//!
//! # Mocks
//!
//! The server's dependencies are the mock set the sudo and domain approval
//! REST tests use; the gates are the brokers' real `PendingRegistry`s,
//! registered on the server's bridges as the launch path registers them, and
//! the inbox is read over real HTTP.

use std::collections::HashMap;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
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

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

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
    let client = Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(format!("{base_url}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    RunningServer {
        base_url,
        state,
        handle,
    }
}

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

/// The session's `security_approval` items in `GET /api/v1/inbox`.
async fn security_items(http: &Client, base_url: &str, session_id: &str) -> Vec<Value> {
    let inbox: Value = http
        .get(format!("{base_url}/api/v1/inbox"))
        .send()
        .await
        .expect("GET /inbox")
        .error_for_status()
        .expect("inbox status")
        .json()
        .await
        .expect("inbox JSON");
    inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| item["kind"] == "security_approval" && item["session"]["id"] == session_id)
        .cloned()
        .collect()
}

/// The session's security items once `done` holds of them (10 s at most).
async fn security_items_until(
    http: &Client,
    base_url: &str,
    session_id: &str,
    what: &str,
    done: impl Fn(&[Value]) -> bool,
) -> Vec<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let items = security_items(http, base_url, session_id).await;
        if done(&items) {
            return items;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the inbox {what}: {items:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn session(server: &RunningServer, prompt: &str) -> String {
    let rest = RestClient::from_url(&server.base_url, AuthConfig::default()).expect("rest client");
    let task = rest.create_task(&task_request(prompt)).await.expect("create task");
    task.session_ids.first().expect("session id").clone()
}

#[tokio::test]
async fn a_parked_sudo_request_is_a_security_approval_item_until_it_is_decided() {
    let server = spawn_server().await;
    let http = Client::builder().no_proxy().timeout(Duration::from_secs(10)).build().unwrap();
    let session_id = session(&server, "a task that needs sudo").await;
    assert!(
        security_items(&http, &server.base_url, &session_id).await.is_empty(),
        "no gate, no item"
    );

    // The session also waits on a question of its own: the gate is listed
    // beside it, as its own item.
    server
        .state
        .session_store
        .add_session_event(
            &session_id,
            ah_rest_api_contract::SessionEvent::agent_question(
                "q-1",
                ah_rest_api_contract::SessionAgentQuestionKind::FreeForm,
                "Which branch?",
                &[],
                u64::try_from(chrono::Utc::now().timestamp_millis()).expect("now"),
            ),
        )
        .await
        .expect("the question");

    let registry = ah_sudo_broker::PendingRegistry::new();
    server.state.sudo_approvals.register(session_id.clone(), registry.clone());
    let request = ah_sudo_broker::SudoApprovalRequest {
        id: 7,
        session_id: session_id.clone(),
        requester: ah_sudo_broker::PeerIdentity {
            uid: Some(1000),
            gid: Some(1000),
            sid: None,
        },
        command: "systemctl restart docker".to_string(),
        reason: Some("the docker daemon is dead".to_string()),
        cwd: "/work".to_string(),
        run_as: "root".to_string(),
        armed: false,
    };
    let parked = registry.clone();
    let decided = std::thread::spawn(move || {
        use ah_sudo_broker::ApprovalDecider as _;
        parked.decide(&request)
    });

    let items = security_items_until(
        &http,
        &server.base_url,
        &session_id,
        "lists the sudo gate",
        |items| !items.is_empty(),
    )
    .await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(
        items[0]["security"],
        json!({ "gate": "sudo", "requestId": 7, "summary": "systemctl restart docker" })
    );
    assert_eq!(items[0]["requestId"], "7");
    let inbox: Value = http
        .get(format!("{}/api/v1/inbox", server.base_url))
        .send()
        .await
        .expect("GET /inbox")
        .json()
        .await
        .expect("inbox JSON");
    let own: Vec<&Value> = inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| item["session"]["id"] == session_id.as_str())
        .collect();
    assert_eq!(own.len(), 2, "the question and the gate: {own:?}");
    assert_ne!(own[0]["id"], own[1]["id"], "each its own item");

    let decision = http
        .post(format!(
            "{}/api/v1/sessions/{session_id}/sudo-approvals/7/decision",
            server.base_url
        ))
        .json(&json!({ "decision": { "action": "allow" } }))
        .send()
        .await
        .expect("POST decision");
    assert!(
        decision.status().is_success(),
        "decision: {}",
        decision.status()
    );
    let outcome = tokio::task::spawn_blocking(move || decided.join().expect("decide thread"))
        .await
        .expect("join")
        .expect("decide");
    assert_eq!(
        outcome.decision,
        ah_sudo_broker::Decision::Allow,
        "the command gets the decision"
    );

    security_items_until(
        &http,
        &server.base_url,
        &session_id,
        "drops the decided gate",
        |items| items.is_empty(),
    )
    .await;
}

#[tokio::test]
async fn a_parked_domain_request_is_an_egress_security_approval_item_until_it_is_decided() {
    let server = spawn_server().await;
    let http = Client::builder().no_proxy().timeout(Duration::from_secs(10)).build().unwrap();
    let session_id = session(&server, "a task that fetches a package").await;

    let registry = ah_egress_broker::PendingRegistry::new();
    server.state.domain_approvals.register(session_id.clone(), registry.clone());
    let request = ah_egress_broker::DomainApprovalRequest {
        id: 3,
        session_id: session_id.clone(),
        requester: ah_egress_broker::PeerIdentity {
            uid: Some(1000),
            gid: Some(1000),
            sid: None,
        },
        host: "registry.npmjs.org".to_string(),
        reason: Some("install the SDK".to_string()),
        cwd: "/work".to_string(),
    };
    let parked = registry.clone();
    let decided = std::thread::spawn(move || {
        use ah_egress_broker::ApprovalDecider as _;
        parked.decide(&request)
    });

    let items = security_items_until(
        &http,
        &server.base_url,
        &session_id,
        "lists the egress gate",
        |items| !items.is_empty(),
    )
    .await;
    assert_eq!(
        items[0]["security"],
        json!({ "gate": "egress", "requestId": 3, "summary": "registry.npmjs.org" })
    );

    let decision = http
        .post(format!(
            "{}/api/v1/sessions/{session_id}/domain-approvals/3/decision",
            server.base_url
        ))
        .json(&json!({ "decision": { "action": "deny" } }))
        .send()
        .await
        .expect("POST decision");
    assert!(
        decision.status().is_success(),
        "decision: {}",
        decision.status()
    );
    let outcome = tokio::task::spawn_blocking(move || decided.join().expect("decide thread"))
        .await
        .expect("join")
        .expect("decide");
    assert_eq!(outcome.decision, ah_egress_broker::Decision::Deny);

    security_items_until(
        &http,
        &server.base_url,
        &session_id,
        "drops the decided gate",
        |items| items.is_empty(),
    )
    .await;
}
