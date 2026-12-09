// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task graphs — `Task-Orchestration-SDK.md` §"Task graphs", M16.
//!
//! The Manager is stateless across invocations by design, so a plan expressed
//! as `await` and `Promise.all` does not survive one. These tests pin the plan
//! as a DOCUMENT the server schedules.
//!
//! The load-bearing one is [`reviewers_that_all_skip_do_not_reach_convergence`].
//! `onFailure: "skip"` must not be a route to manufacturing a clean round: a
//! campaign whose reviewers keep timing out would otherwise skip its way to two
//! "clean" rounds and declare the work done. It carries its own control — the
//! same graph with reviewers that actually report converges — so it cannot pass
//! merely by never converging.
//!
//! No provider is reached: sessions are driven by pushing status events into
//! the store, which is what the read-only test server's absent executor would
//! otherwise have done (campaign test policy, M14).

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, SessionEvent, SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, models::SessionStore,
    sdk_auth::SdkTokenIssuer, state::AppState, task_graph::AdmissionFunding,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct RunningServer {
    base_url: String,
    sdk_issuer: Arc<SdkTokenIssuer>,
    session_store: Arc<dyn SessionStore>,
    handle: JoinHandle<()>,
}

impl RunningServer {
    fn api_url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base_url)
    }

    fn manager_token(&self, task_id: &str) -> String {
        self.sdk_issuer.mint_manager_token(task_id).expect("mint manager token")
    }

    /// A token for a sub-session, which is the same credential with a different
    /// role. Until M16 nothing could mint one, so the role gate could not be
    /// tested from the outside at all.
    fn sub_session_token(&self, task_id: &str, role: &str) -> String {
        self.sdk_issuer
            .mint_token_for_role(task_id, role, None, None)
            .expect("mint sub-session token")
    }

    /// Drive a session to a terminal status, as its executor would.
    ///
    /// The read-only test server runs none, so a node's session would otherwise
    /// sit at `queued` forever and every graph would be trivially "still
    /// running". Pushing the status EVENT rather than rewriting the record is
    /// deliberate: it is the same path a real executor uses, and the scheduler
    /// reads the event log for exactly that reason.
    async fn end_session(&self, session_id: &str, status: SessionStatus) {
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::status(status, chrono::Utc::now().timestamp_millis() as u64),
            )
            .await
            .expect("push terminal session status");
    }
}

async fn stop(server: RunningServer) {
    server.handle.abort();
    let _ = server.handle.await;
}

async fn start_server(
    temp: &Path,
    install: impl FnOnce(&mut AppState),
) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        api_key: None,
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    install(&mut state);

    let sdk_issuer = Arc::clone(&state.sdk_tokens);
    let session_store = Arc::clone(&state.session_store);
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });

    let http = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = http.get(&healthz).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    Ok(RunningServer {
        base_url,
        sdk_issuer,
        session_store,
        handle,
    })
}

fn noop(_state: &mut AppState) {}

async fn create_task(server: &RunningServer, workspace: &Path) -> anyhow::Result<String> {
    std::fs::create_dir_all(workspace)?;
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "a campaign whose plan is a durable graph".to_string(),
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
    };
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let created: CreateTaskResponse = client.create_task(&request).await?;
    Ok(created.task_id)
}

async fn put_graph(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
    graph: Value,
    if_match: &str,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .put(server.api_url(&format!("/tasks/{task_id}/graph")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .header("If-Match", if_match)
        .json(&graph)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    let parsed = serde_json::from_str(&text).unwrap_or(Value::String(text));
    Ok((status, parsed))
}

async fn read_graph(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
) -> anyhow::Result<Value> {
    let response = http
        .get(server.api_url(&format!("/tasks/{task_id}/graph")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "readGraph failed {status}: {text}"
    );
    Ok(serde_json::from_str(&text)?)
}

async fn submit_result(
    http: &Client,
    server: &RunningServer,
    token: &str,
    session_id: &str,
    body: Value,
) -> anyhow::Result<StatusCode> {
    Ok(http
        .post(server.api_url(&format!("/sessions/{session_id}/result")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(&body)
        .send()
        .await?
        .status())
}

fn node<'a>(graph: &'a Value, id: &str) -> &'a Value {
    graph["nodes"]
        .as_array()
        .expect("nodes array")
        .iter()
        .find(|node| node["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("node {id} is missing from {graph}"))
}

fn status_of(graph: &Value, id: &str) -> String {
    node(graph, id)["status"].as_str().expect("status").to_string()
}

fn session_of(graph: &Value, id: &str) -> String {
    node(graph, id)["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("node {id} has no bound session in {graph}"))
        .to_string()
}

/// Finish a node's session with a validated result, then complete it.
async fn complete_node(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
    node_id: &str,
    result: Value,
) -> anyhow::Result<()> {
    let graph = read_graph(http, server, token, task_id).await?;
    let session_id = session_of(&graph, node_id);
    let status = submit_result(http, server, token, &session_id, result).await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "submitResult for {node_id} returned {status}"
    );
    server.end_session(&session_id, SessionStatus::Completed).await;
    Ok(())
}

/// Fail a node's session, as a reviewer that errored or timed out would.
async fn fail_node(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
    node_id: &str,
) -> anyhow::Result<()> {
    let graph = read_graph(http, server, token, task_id).await?;
    let session_id = session_of(&graph, node_id);
    server.end_session(&session_id, SessionStatus::Failed).await;
    Ok(())
}

/// One implementation node, two reviewers that depend on it.
fn review_round_graph(reviewer_on_failure: &str) -> Value {
    json!({
        "nodes": [
            { "id": "impl", "role": "implementation", "prompt": "Implement M2." },
            {
                "id": "review-correctness", "role": "reviewer",
                "prompt": "Review {{ inputs.impl.summary }} for correctness.",
                "dependsOn": ["impl"],
                "onFailure": reviewer_on_failure
            },
            {
                "id": "review-security", "role": "reviewer",
                "prompt": "Review {{ inputs.impl.summary }} for security.",
                "dependsOn": ["impl"],
                "onFailure": reviewer_on_failure
            }
        ]
    })
}

// ---------------------------------------------------------------------------
// Submission-time refusals
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_cycle_is_refused_at_submission_naming_the_cycle() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), noop).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "nodes": [
                { "id": "a", "role": "implementation", "prompt": "a", "dependsOn": ["c"] },
                { "id": "b", "role": "implementation", "prompt": "b", "dependsOn": ["a"] },
                { "id": "c", "role": "implementation", "prompt": "c", "dependsOn": ["b"] }
            ]
        }),
        "*",
    )
    .await?;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "graph_cycle");
    let cycle: Vec<String> = body["cycle"]
        .as_array()
        .expect("the response must NAME the cycle, not merely report one")
        .iter()
        .map(|id| id.as_str().unwrap_or_default().to_string())
        .collect();
    for id in ["a", "b", "c"] {
        assert!(
            cycle.contains(&id.to_string()),
            "cycle {cycle:?} omits {id}"
        );
    }

    // And nothing was stored: a refused plan must not become the task's plan.
    let read = read_graph(&http, &server, &token, &task_id).await?;
    assert!(
        read["graph"]["nodes"].as_array().is_none_or(|nodes| nodes.is_empty()),
        "a refused graph must not be persisted: {read}"
    );

    stop(server).await;
    Ok(())
}

#[tokio::test]
async fn a_node_naming_infrastructure_is_refused() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), noop).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    // Mirrors the existing spawnSession envelope assertions: the node may say
    // WHAT it needs done, never WHAT to run it on.
    for field in ["agent", "model", "executor", "sandbox", "llmProvider"] {
        let mut node = json!({ "id": "impl", "role": "implementation", "prompt": "go" });
        node[field] = json!("something-the-user-did-not-provision");
        let (status, body) = put_graph(
            &http,
            &server,
            &token,
            &task_id,
            json!({ "nodes": [node] }),
            "*",
        )
        .await?;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "a node naming `{field}` must be refused, got {body}"
        );
        assert_eq!(body["error"], "graph_node_names_infrastructure", "{body}");
        assert!(
            body["detail"].as_str().unwrap_or_default().contains(field),
            "the refusal must name the field that was reached for: {body}"
        );
    }

    stop(server).await;
    Ok(())
}

#[tokio::test]
async fn an_input_that_is_not_a_dependency_is_refused() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), noop).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "nodes": [
                { "id": "impl", "role": "implementation", "prompt": "go" },
                {
                    "id": "review", "role": "reviewer",
                    "prompt": "Review {{ inputs.impl.summary }}",
                    "dependsOn": []
                }
            ]
        }),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "graph_unknown_input", "{body}");

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Authorization
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_sub_session_token_reads_the_graph_and_is_refused_put_graph() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), noop).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let manager = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(
        &http,
        &server,
        &manager,
        &task_id,
        review_round_graph("skip"),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    // A reviewer reading the plan it is part of is how it learns what it is
    // reviewing. Reading is deliberately open.
    for role in ["reviewer", "implementation", "supervisor"] {
        let token = server.sub_session_token(&task_id, role);
        let read = read_graph(&http, &server, &token, &task_id).await?;
        assert_eq!(read["nodes"].as_array().expect("nodes").len(), 3);
    }

    // Rewriting the plan is not. `putGraph` replaces what every sibling session
    // in the task is scheduled by: a prompt-injected reviewer that could reach
    // it could delete the reviewers that disagree with it.
    for role in [
        "reviewer",
        "implementation",
        "research",
        "synthesizer",
        "auditor",
    ] {
        let token = server.sub_session_token(&task_id, role);
        let (status, body) = put_graph(
            &http,
            &server,
            &token,
            &task_id,
            review_round_graph("skip"),
            "*",
        )
        .await?;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "role '{role}' must not be able to rewrite the plan, got {body}"
        );
    }

    // The allowlist admits exactly two roles, and `supervisor` is one of them —
    // asserted so a future author cannot narrow the gate to `manager` alone
    // without a test going red.
    let supervisor = server.sub_session_token(&task_id, "supervisor");
    let (status, _) = put_graph(
        &http,
        &server,
        &supervisor,
        &task_id,
        review_round_graph("skip"),
        "*",
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "supervisor must be able to putGraph"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The load-bearing assertion
// ---------------------------------------------------------------------------

/// **A graph whose reviewers all `skip` must FAIL to converge.**
///
/// Without this, `onFailure: "skip"` is a route to manufacturing convergence: a
/// campaign whose reviewers keep timing out skips its way to two "clean" rounds
/// and declares the work done. The assertion is on the GATE'S COUNT, not on any
/// reviewer's text — the reviewers never produced text, which is the point.
#[tokio::test]
async fn reviewers_that_all_skip_do_not_reach_convergence() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), noop).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        review_round_graph("skip"),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    complete_node(
        &http,
        &server,
        &token,
        &task_id,
        "impl",
        json!({ "summary": "rotated the refresh token" }),
    )
    .await?;

    // Both reviewers error. `onFailure: skip` marks them skipped and the graph
    // continues — which is exactly the situation a permissive gate would read
    // as two clean rounds.
    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(status_of(&graph, "review-correctness"), "running");
    assert_eq!(status_of(&graph, "review-security"), "running");
    fail_node(&http, &server, &token, &task_id, "review-correctness").await?;
    fail_node(&http, &server, &token, &task_id, "review-security").await?;

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    for reviewer in ["review-correctness", "review-security"] {
        assert_eq!(status_of(&graph, reviewer), "skipped");
        assert!(
            !node(&graph, reviewer).as_object().expect("node object").contains_key("result"),
            "a skipped node's result must be ABSENT, not null: {}",
            node(&graph, reviewer)
        );
    }

    let gate = &graph["convergence"];
    assert_eq!(
        gate["cleanReviewers"], 0,
        "a skipped reviewer certified nothing: {gate}"
    );
    assert_eq!(gate["dirtyReviewers"], 0, "{gate}");
    assert_eq!(gate["converged"], false, "{gate}");
    assert_eq!(
        gate["stalled"], true,
        "nothing is left to run and the round is not clean: {gate}"
    );
    assert_eq!(
        gate["uncountedReviewers"].as_array().expect("list").len(),
        2
    );
    let reason = gate["reason"].as_str().expect("the gate must say WHY");
    assert!(
        reason.contains("uncounted") || reason.contains("clean reviewers"),
        "the stall reason must be actionable: {reason}"
    );

    stop(server).await;
    Ok(())
}

/// The control for the test above.
///
/// Without it, a gate that simply never converges would pass the security
/// assertion — and a gate that never converges is not a gate either.
#[tokio::test]
async fn two_reviewers_that_actually_report_do_converge() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), noop).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        review_round_graph("skip"),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    complete_node(
        &http,
        &server,
        &token,
        &task_id,
        "impl",
        json!({ "summary": "rotated the refresh token" }),
    )
    .await?;
    for reviewer in ["review-correctness", "review-security"] {
        complete_node(
            &http,
            &server,
            &token,
            &task_id,
            reviewer,
            json!({ "findings": [] }),
        )
        .await?;
    }

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let gate = &graph["convergence"];
    assert_eq!(gate["cleanReviewers"], 2, "{gate}");
    assert_eq!(gate["converged"], true, "{gate}");
    assert_eq!(gate["stalled"], false, "{gate}");

    stop(server).await;
    Ok(())
}

/// `failed` arrives by a different path than `skipped` — the graph halts rather
/// than continuing — so the exclusion is asserted separately.
#[tokio::test]
async fn failed_reviewers_are_excluded_from_the_clean_count() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), noop).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    // `fail` is the DEFAULT, and this graph names nothing, so it is what a node
    // that says nothing about failure gets.
    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "nodes": [
                { "id": "impl", "role": "implementation", "prompt": "Implement M2." },
                {
                    "id": "review-correctness", "role": "reviewer",
                    "prompt": "Review {{ inputs.impl.summary }} for correctness.",
                    "dependsOn": ["impl"]
                },
                {
                    "id": "review-security", "role": "reviewer",
                    "prompt": "Review {{ inputs.impl.summary }} for security.",
                    "dependsOn": ["impl"]
                }
            ]
        }),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    complete_node(
        &http,
        &server,
        &token,
        &task_id,
        "impl",
        json!({ "summary": "rotated the refresh token" }),
    )
    .await?;
    // One reviewer reports clean; the other fails. One clean reviewer is below
    // the floor, and the failed one must not make up the difference.
    complete_node(
        &http,
        &server,
        &token,
        &task_id,
        "review-correctness",
        json!({ "findings": [] }),
    )
    .await?;
    fail_node(&http, &server, &token, &task_id, "review-security").await?;

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(status_of(&graph, "review-security"), "failed");
    let gate = &graph["convergence"];
    assert_eq!(
        gate["cleanReviewers"], 1,
        "a failed reviewer must not be counted clean: {gate}"
    );
    assert_eq!(gate["converged"], false, "{gate}");
    assert_eq!(gate["stalled"], true, "{gate}");
    assert!(
        graph["halted"].is_string(),
        "onFailure: fail halts admission and says so: {graph}"
    );

    stop(server).await;
    Ok(())
}

/// A funding refusal that defers every reviewer.
///
/// M17 supplies the accounting; M16 supplies the transition and the exclusion,
/// because `deferred` arrives late in a long campaign — precisely when the
/// temptation to accept a thinner review is highest.
#[derive(Debug)]
struct RefuseToFundReviewers;

#[async_trait::async_trait]
impl AdmissionFunding for RefuseToFundReviewers {
    async fn may_admit(&self, _task_id: &str, node_id: &str) -> Result<(), String> {
        if node_id.starts_with("review") {
            Err("task budget exhausted: 0 remaining".to_string())
        } else {
            Ok(())
        }
    }
}

#[tokio::test]
async fn deferred_reviewers_are_excluded_from_the_clean_count() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), |state| {
        state.graph_admission = Arc::new(RefuseToFundReviewers);
    })
    .await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        review_round_graph("skip"),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    complete_node(
        &http,
        &server,
        &token,
        &task_id,
        "impl",
        json!({ "summary": "rotated the refresh token" }),
    )
    .await?;

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    for reviewer in ["review-correctness", "review-security"] {
        assert_eq!(
            status_of(&graph, reviewer),
            "deferred",
            "an unfunded node is deferred, not failed: {graph}"
        );
        assert!(
            !node(&graph, reviewer).as_object().expect("object").contains_key("result"),
            "a deferred node produced nothing"
        );
    }
    let gate = &graph["convergence"];
    assert_eq!(
        gate["cleanReviewers"], 0,
        "budget exhaustion must not buy a clean round: {gate}"
    );
    assert_eq!(gate["converged"], false, "{gate}");
    assert_eq!(gate["stalled"], true, "{gate}");
    assert_eq!(
        gate["uncountedReviewers"].as_array().expect("list").len(),
        2
    );
    assert!(
        gate["reason"].as_str().unwrap_or_default().contains("deferred"),
        "the reason must name the deferral: {gate}"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Data binding, durability, limits
// ---------------------------------------------------------------------------

#[tokio::test]
async fn depends_on_binds_data_as_well_as_order() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), noop).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        review_round_graph("skip"),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    complete_node(
        &http,
        &server,
        &token,
        &task_id,
        "impl",
        json!({ "summary": "rotated the refresh token on reuse" }),
    )
    .await?;

    // The reviewer's prompt carries the dependency's VALIDATED result, not its
    // transcript and not a session id the reviewer would have to go and fetch.
    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let session_id = session_of(&graph, "review-correctness");
    let sessions: Value = http
        .get(server.api_url(&format!("/tasks/{task_id}/sessions")))
        .send()
        .await?
        .json()
        .await?;
    let prompt = sessions["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .find(|session| session["id"].as_str() == Some(&session_id))
        .expect("the reviewer's session")["prompt"]
        .as_str()
        .expect("prompt")
        .to_string();
    assert!(
        prompt.contains("rotated the refresh token on reuse"),
        "inputs.impl.summary must resolve to the dependency's result: {prompt}"
    );
    assert!(
        !prompt.contains("{{"),
        "no template may survive into the session prompt: {prompt}"
    );

    stop(server).await;
    Ok(())
}

/// A dependent that reads a result its dependency never produced is an ERROR,
/// not an empty string.
///
/// Reachable because a node can succeed without submitting a result at all —
/// which is what a `skipped` node's absent result looks like from the reader's
/// side, and the case an empty-string substitution would silently paper over by
/// asking a reviewer to review nothing.
#[tokio::test]
async fn a_dependent_reading_an_absent_result_fails_rather_than_rendering_empty()
-> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), noop).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        review_round_graph("skip"),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    // `impl` completes WITHOUT ever submitting a result.
    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let impl_session = session_of(&graph, "impl");
    server.end_session(&impl_session, SessionStatus::Completed).await;

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(status_of(&graph, "impl"), "succeeded");
    for reviewer in ["review-correctness", "review-security"] {
        assert_eq!(
            status_of(&graph, reviewer),
            "skipped",
            "an unrenderable prompt is a node failure under its own onFailure \
             policy, never an empty substitution: {graph}"
        );
        let reason = node(&graph, reviewer)["reason"].as_str().unwrap_or_default();
        assert!(
            reason.contains("has no result") || reason.contains("produced nothing"),
            "the reason must name the absent input: {reason}"
        );
    }
    // And nothing ran: no reviewer session was created for an empty review.
    let sessions: Value = http
        .get(server.api_url(&format!("/tasks/{task_id}/sessions")))
        .send()
        .await?
        .json()
        .await?;
    let reviewer_sessions = sessions["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .filter(|session| session["labels"]["sdk.role"].as_str() == Some("reviewer"))
        .count();
    assert_eq!(
        reviewer_sessions, 0,
        "a reviewer must not be spawned to review nothing"
    );

    stop(server).await;
    Ok(())
}

/// A node's `outputSchema` — including one reached by `$ref` — is the shape its
/// session is actually held to.
///
/// The declaration is compiled at SUBMISSION, where the plan's author is, so an
/// unusable schema is a `400` against the Manager rather than a failure charged
/// to the session that obeyed it. And it is then enforced at the session, which
/// is the M15 machinery the edge depends on: without a declared shape an edge
/// can only carry prose, and the graph degenerates into "run these in an order"
/// with the Manager still doing the parsing.
#[tokio::test]
async fn a_node_output_schema_is_compiled_at_submission_and_enforced_at_the_session()
-> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), noop).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    // An uncompilable schema is refused, and named.
    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "nodes": [{
                "id": "impl", "role": "implementation", "prompt": "go",
                "outputSchema": { "type": "not-a-json-schema-type" }
            }]
        }),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "graph_invalid_output_schema", "{body}");

    // So is a `$ref` the graph's own `schemas` map does not define.
    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "nodes": [{
                "id": "impl", "role": "implementation", "prompt": "go",
                "outputSchema": { "$ref": "#/schemas/Nowhere" }
            }],
            "schemas": { "ImplReport": { "type": "object" } }
        }),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "graph_unresolved_schema_ref", "{body}");

    // A resolvable one reaches the session and is enforced there.
    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "nodes": [{
                "id": "impl", "role": "implementation", "prompt": "go",
                "outputSchema": { "$ref": "#/schemas/ImplReport" }
            }],
            "schemas": {
                "ImplReport": {
                    "type": "object",
                    "required": ["summary"],
                    "properties": { "summary": { "type": "string" } }
                }
            }
        }),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let session_id = session_of(&graph, "impl");
    assert_eq!(
        submit_result(
            &http,
            &server,
            &token,
            &session_id,
            json!({ "summary": 42 })
        )
        .await?,
        StatusCode::UNPROCESSABLE_ENTITY,
        "the node's declared shape must be enforced at its session"
    );
    assert_eq!(
        submit_result(
            &http,
            &server,
            &token,
            &session_id,
            json!({ "summary": "rotated the token" })
        )
        .await?,
        StatusCode::OK
    );

    stop(server).await;
    Ok(())
}

#[tokio::test]
async fn a_restarted_manager_resumes_without_re_running_a_succeeded_node() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), noop).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        review_round_graph("skip"),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    complete_node(
        &http,
        &server,
        &token,
        &task_id,
        "impl",
        json!({ "summary": "rotated the refresh token" }),
    )
    .await?;
    let before = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(status_of(&before, "impl"), "succeeded");
    let impl_session_before = session_of(&before, "impl");
    let impl_attempts_before = node(&before, "impl")["attempts"].clone();
    let etag_before = before["etag"].as_str().expect("etag").to_string();

    // Kill the Manager's whole world and bring it back. It holds no call stack
    // to lose, which is the point: the plan is on disk.
    stop(server).await;
    let server = start_server(temp.path(), noop).await?;
    let token = server.manager_token(&task_id);

    let after = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(
        status_of(&after, "impl"),
        "succeeded",
        "a succeeded node must survive the restart: {after}"
    );
    assert_eq!(
        session_of(&after, "impl"),
        impl_session_before,
        "a succeeded node must not be re-bound to a fresh session"
    );
    assert_eq!(
        node(&after, "impl")["attempts"],
        impl_attempts_before,
        "a succeeded node must not be re-admitted"
    );
    assert_eq!(
        node(&after, "impl")["result"]["summary"],
        json!("rotated the refresh token"),
        "the dependency's validated result must survive too"
    );
    assert_eq!(
        after["etag"].as_str(),
        Some(etag_before.as_str()),
        "the ETag covers the plan, which did not change"
    );
    assert_eq!(after["graph"]["nodes"].as_array().expect("nodes").len(), 3);

    stop(server).await;
    Ok(())
}

#[tokio::test]
async fn a_stale_if_match_cannot_replace_the_plan() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), noop).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, first) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        review_round_graph("skip"),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    let etag = first["etag"].as_str().expect("etag").to_string();

    // A second, different plan lands against the current ETag.
    let (status, _) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "nodes": [{ "id": "solo", "role": "implementation", "prompt": "just this" }] }),
        &etag,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);

    // A Manager still holding the first ETag is refused rather than silently
    // overwriting the round that replaced it.
    let (status, _) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        review_round_graph("skip"),
        &etag,
    )
    .await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);

    // And a PUT with no If-Match at all is a request error, not a blind write.
    let response = http
        .put(server.api_url(&format!("/tasks/{task_id}/graph")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(&review_round_graph("skip"))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    stop(server).await;
    Ok(())
}

#[tokio::test]
async fn get_sdk_reports_the_graph_limits() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), noop).await?;
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let body: Value = http
        .get(server.api_url("/sdk"))
        .header("Authorization", format!("AhSdkToken {token}"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(body["limits"]["graphNodes"], 512, "{body}");
    assert_eq!(body["limits"]["graphDepth"], 32, "{body}");
    let capabilities: Vec<&str> = body["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(capabilities.contains(&"readGraph"), "{body}");
    assert!(capabilities.contains(&"putGraph"), "{body}");
    // `pipeline` and `parallel` are client-side constructors. Advertising them
    // would be advertising an endpoint that does not exist.
    assert!(!capabilities.contains(&"pipeline"), "{body}");
    assert!(!capabilities.contains(&"parallel"), "{body}");

    // The reported ceiling is the ENFORCED one.
    let nodes: Vec<Value> = (0..513)
        .map(|index| json!({ "id": format!("n{index}"), "role": "implementation", "prompt": "x" }))
        .collect();
    let (status, rejected) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "nodes": nodes }),
        "*",
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
    assert_eq!(rejected["error"], "graph_too_large", "{rejected}");

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The absent barrier is real, not merely documented
// ---------------------------------------------------------------------------

/// Drive every running node to completion after its scripted duration.
///
/// The DURATIONS are the fixture's; the SCHEDULE is the server's. That split is
/// what makes this a wall-clock measurement of the scheduler rather than of the
/// test: nothing here decides what may start, only how long a started thing
/// takes.
async fn run_graph_to_completion(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
    durations: &HashMap<&str, Duration>,
) -> anyhow::Result<Duration> {
    let started = tokio::time::Instant::now();
    let mut node_started: HashMap<String, tokio::time::Instant> = HashMap::new();
    let deadline = started + Duration::from_secs(60);

    loop {
        let graph = read_graph(http, server, token, task_id).await?;
        let nodes = graph["nodes"].as_array().expect("nodes").clone();
        if nodes.iter().all(|node| {
            matches!(
                node["status"].as_str(),
                Some("succeeded" | "failed" | "skipped" | "deferred")
            )
        }) {
            return Ok(started.elapsed());
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "graph did not finish: {graph}"
        );

        for node in &nodes {
            if node["status"].as_str() != Some("running") {
                continue;
            }
            let id = node["id"].as_str().expect("id").to_string();
            let entry = node_started.entry(id.clone()).or_insert_with(tokio::time::Instant::now);
            let duration = durations.get(id.as_str()).copied().unwrap_or(Duration::from_millis(10));
            if entry.elapsed() >= duration {
                let session_id = node["sessionId"].as_str().expect("session").to_string();
                submit_result(http, server, token, &session_id, json!({ "findings": [] })).await?;
                server.end_session(&session_id, SessionStatus::Completed).await;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `pipeline` beats the equivalent staged `parallel`, in wall clock.
///
/// Two items whose costs are inverted: A is slow to implement and quick to
/// review, B the reverse. A pipeline's makespan is `max(a_i + b_i)`; a staged
/// barrier's is `max(a_i) + max(b_i)`, and those differ precisely because the
/// two maxima come from different items. That is the cost the spec says a
/// barrier charges "for every item, per stage", and it is why `pipeline` is the
/// default rather than a matter of taste.
#[tokio::test]
async fn pipeline_finishes_strictly_before_the_equivalent_staged_parallel() -> anyhow::Result<()> {
    let durations: HashMap<&str, Duration> = HashMap::from([
        ("impl-a", Duration::from_millis(800)),
        ("review-a", Duration::from_millis(80)),
        ("impl-b", Duration::from_millis(80)),
        ("review-b", Duration::from_millis(800)),
    ]);

    // No barrier: each item runs through both stages on its own schedule.
    let pipeline = json!({
        "nodes": [
            { "id": "impl-a", "role": "implementation", "prompt": "implement a" },
            { "id": "impl-b", "role": "implementation", "prompt": "implement b" },
            { "id": "review-a", "role": "reviewer", "prompt": "review a", "dependsOn": ["impl-a"] },
            { "id": "review-b", "role": "reviewer", "prompt": "review b", "dependsOn": ["impl-b"] }
        ]
    });
    // A barrier: no review starts until every implementation has finished.
    let staged = json!({
        "nodes": [
            { "id": "impl-a", "role": "implementation", "prompt": "implement a" },
            { "id": "impl-b", "role": "implementation", "prompt": "implement b" },
            {
                "id": "review-a", "role": "reviewer", "prompt": "review a",
                "dependsOn": ["impl-a", "impl-b"]
            },
            {
                "id": "review-b", "role": "reviewer", "prompt": "review b",
                "dependsOn": ["impl-a", "impl-b"]
            }
        ]
    });

    let mut elapsed = Vec::new();
    for graph in [pipeline, staged] {
        let temp = tempfile::tempdir()?;
        let server = start_server(temp.path(), noop).await?;
        let task_id = create_task(&server, &temp.path().join("workspace")).await?;
        let token = server.manager_token(&task_id);
        let http = Client::new();
        let (status, body) = put_graph(&http, &server, &token, &task_id, graph, "*").await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        elapsed.push(run_graph_to_completion(&http, &server, &token, &task_id, &durations).await?);
        stop(server).await;
    }

    let (pipelined, barriered) = (elapsed[0], elapsed[1]);
    // The theoretical gap is 880ms vs 1600ms. Requiring a 300ms margin rather
    // than a bare `<` keeps this an assertion about the barrier and not about
    // scheduling jitter.
    assert!(
        pipelined + Duration::from_millis(300) < barriered,
        "the absent barrier must be real: pipeline {pipelined:?} vs staged parallel {barriered:?}"
    );

    Ok(())
}
