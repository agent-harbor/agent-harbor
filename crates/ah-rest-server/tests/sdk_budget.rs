// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The spend budget — `Task-Orchestration-SDK.md` §"Spend budget", M17.
//!
//! `AskAccounting` already caps asks per task. Sub-session token spend had no
//! equivalent, which left a long campaign exactly two behaviours: stop far too
//! early, or take a `429` in the middle of a review round and lose the round.
//!
//! The load-bearing assertion is
//! [`an_admitted_session_runs_to_completion_and_the_next_one_is_refused`]:
//! admission is checked BEFORE work starts, so the failure mode is "the next
//! thing did not start" rather than "the thing that was running got killed
//! halfway". A half-finished implementation session is worse than none, because
//! someone has to work out which half — so the test asserts on what was NOT
//! touched as hard as on what was refused.
//!
//! Assertions read `GET /tasks/{tid}/budget` and the `429` body, per
//! `E2E-Orchestration-SDK-Testing-Design.md` §"The assertion surface" — never
//! transcript prose.
//!
//! No provider is reached and no agent is mocked: sessions are driven by pushing
//! the status and `turn_complete` EVENTS a real executor pushes, which is the
//! same seam M16's graph tests use (campaign test policy, M14).

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, SessionEvent, SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, budget, dependencies::DefaultServerDependencies, models::SessionStore,
    sdk_auth::SdkTokenIssuer,
};
use reqwest::{Client, Method, StatusCode};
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

    /// Drive a session to a terminal status, as its executor would.
    async fn end_session(&self, session_id: &str, status: SessionStatus) {
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::status(status, chrono::Utc::now().timestamp_millis() as u64),
            )
            .await
            .expect("push terminal session status");
    }

    /// Report a turn's token usage, as the executor does from the provider's
    /// own `usage` block.
    ///
    /// This is the server-side end of M20's `usage:` scenario directive: the
    /// directive tells the mocked provider what to put on the wire, the executor
    /// turns that into `turn_complete`, and this is the event the budget reads.
    /// Pushing the EVENT rather than rewriting a counter is deliberate — it is
    /// the same path a real run takes, and the reason a scripted usage figure can
    /// reach `GET /budget` at all.
    async fn report_usage(&self, session_id: &str, input_tokens: u64, output_tokens: u64) {
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::turn_complete(
                    "end_turn",
                    input_tokens,
                    output_tokens,
                    chrono::Utc::now().timestamp_millis() as u64,
                ),
            )
            .await
            .expect("push turn_complete");
    }

    async fn session_status(&self, session_id: &str) -> String {
        let events = self
            .session_store
            .get_session_events(session_id)
            .await
            .expect("read session events");
        let mut status = "queued".to_string();
        for event in &events {
            if let SessionEvent::Status(event) = event {
                status = event.status.to_string();
            }
        }
        status
    }
}

async fn stop(server: RunningServer) {
    server.handle.abort();
    let _ = server.handle.await;
}

async fn start_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        api_key: None,
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (state, _abort_handles) = deps.into_state_with_abort_handles();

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

/// Create a task, optionally declaring the spend ceiling it is created with.
///
/// The ceiling rides in `labels`, the same create-task extension point
/// `agentHarbor.taskTitle` uses. That is the ONLY place it can be set: every
/// route that could otherwise raise it is refused, which
/// [`no_sdk_route_raises_the_ceiling`] pins.
async fn create_task_with_budget(
    server: &RunningServer,
    workspace: &Path,
    ceiling: Option<&str>,
) -> anyhow::Result<String> {
    std::fs::create_dir_all(workspace)?;
    let mut labels = HashMap::new();
    if let Some(total) = ceiling {
        labels.insert("agentHarbor.budgetTotal".to_string(), total.to_string());
    }
    let request = CreateTaskRequest {
        org_id: None,
        project_id: None,
        prompt: "a campaign that can see its ceiling coming".to_string(),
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
        extras: None,
        manager: None,
        labels,
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
    };
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let created: CreateTaskResponse = client.create_task(&request).await?;

    // Task creation anchors a startup session, and the read-only test server
    // runs no executor — so it would sit `queued` forever holding its whole
    // reservation and every figure below would be measured against a session
    // that never runs. In a real deployment that session is the Manager and its
    // reservation is correct; here it is settled immediately so the assertions
    // are about the work the test drives.
    let sessions: Value = Client::new()
        .get(server.api_url(&format!("/tasks/{}/sessions", created.task_id)))
        .send()
        .await?
        .json()
        .await?;
    for session in sessions["sessions"].as_array().cloned().unwrap_or_default() {
        if let Some(id) = session["id"].as_str() {
            server.end_session(id, SessionStatus::Completed).await;
        }
    }

    Ok(created.task_id)
}

async fn read_budget(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
) -> anyhow::Result<Value> {
    let response = http
        .get(server.api_url(&format!("/tasks/{task_id}/budget")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "GET /budget failed {status}: {text}"
    );
    Ok(serde_json::from_str(&text)?)
}

async fn put_graph(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
    graph: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .put(server.api_url(&format!("/tasks/{task_id}/graph")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .header("If-Match", "*")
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

async fn spawn_session(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .post(server.api_url(&format!("/tasks/{task_id}/sub-sessions")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    let parsed = serde_json::from_str(&text).unwrap_or(Value::String(text));
    Ok((status, parsed))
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

/// One implementation node, two reviewers that depend on it.
fn review_round_graph() -> Value {
    json!({
        "nodes": [
            { "id": "impl", "role": "implementation", "prompt": "Implement M2." },
            {
                "id": "review-a", "role": "reviewer",
                "prompt": "Review {{ inputs.impl.summary }} for correctness.",
                "dependsOn": ["impl"]
            },
            {
                "id": "review-b", "role": "reviewer",
                "prompt": "Review {{ inputs.impl.summary }} for security.",
                "dependsOn": ["impl"]
            }
        ]
    })
}

// ---------------------------------------------------------------------------
// The endpoint
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_budget_reports_the_ceiling_the_task_was_created_with() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = Client::new();

    // A task with no declared ceiling is UNCAPPED, not broke. Every task in the
    // tree predates this milestone, and a default of zero would stop them all.
    let uncapped = create_task_with_budget(&server, &temp.path().join("uncapped"), None).await?;
    let token = server.manager_token(&uncapped);
    let budget = read_budget(&http, &server, &token, &uncapped).await?;
    assert_eq!(budget["unit"], "tokens", "{budget}");
    assert!(budget["total"].is_null(), "uncapped means null: {budget}");
    assert!(
        budget["remaining"].is_null(),
        "JSON has no Infinity; uncapped remaining is null: {budget}"
    );
    assert_eq!(budget["spent"], 0.0, "{budget}");
    assert_eq!(budget["reserved"], 0.0, "{budget}");
    assert_eq!(budget["breakdown"]["asks"], 0.0, "{budget}");
    assert_eq!(budget["breakdown"]["sessions"], 0.0, "{budget}");

    let capped =
        create_task_with_budget(&server, &temp.path().join("capped"), Some("250000")).await?;
    let token = server.manager_token(&capped);
    let budget = read_budget(&http, &server, &token, &capped).await?;
    assert_eq!(budget["total"], 250_000.0, "{budget}");
    assert_eq!(budget["remaining"], 250_000.0, "{budget}");

    // A Manager that has to discover the ceiling by hitting one has already
    // spent the tokens composing the round it cannot afford, so the capability
    // is advertised rather than merely present.
    let capabilities: Value = http
        .get(server.api_url("/sdk"))
        .header("Authorization", format!("AhSdkToken {token}"))
        .send()
        .await?
        .json()
        .await?;
    let names: Vec<&str> = capabilities["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(names.contains(&"budget"), "{names:?}");
    // And no writing counterpart is advertised, because none exists.
    for absent in ["setBudget", "writeBudget", "putBudget"] {
        assert!(!names.contains(&absent), "{names:?} advertises {absent}");
    }

    stop(server).await;
    Ok(())
}

/// The M20 link: a session's reported token usage is what `GET /budget` reports.
///
/// M20 made per-turn usage a scenario DIRECTIVE — without it no M17 case could
/// be written at all. This asserts the server-side half of that chain: the
/// `turn_complete` event an executor emits from the provider's `usage` block is
/// exactly what the budget counts, in the numbers reported rather than in a
/// behaviour that could pass for another reason.
#[tokio::test]
async fn the_budget_reports_the_token_usage_the_sessions_reported() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id =
        create_task_with_budget(&server, &temp.path().join("workspace"), Some("500000")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "reviewer", "prompt": "Review the diff." }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let session_id = body["id"].as_str().expect("session id").to_string();

    // Two turns, exactly as a scripted `usage:` block would produce.
    server.report_usage(&session_id, 41_000, 850).await;
    server.report_usage(&session_id, 12_000, 300).await;
    server.end_session(&session_id, SessionStatus::Completed).await;

    let budget = read_budget(&http, &server, &token, &task_id).await?;
    let expected = (41_000 + 850 + 12_000 + 300) as f64;
    assert_eq!(
        budget["spent"], expected,
        "the budget must report exactly what the turns reported: {budget}"
    );
    assert_eq!(budget["breakdown"]["sessions"], expected, "{budget}");
    assert_eq!(budget["breakdown"]["asks"], 0.0, "{budget}");
    assert_eq!(budget["remaining"], 500_000.0 - expected, "{budget}");
    assert_eq!(
        budget["reserved"], 0.0,
        "a finished session reserves nothing: {budget}"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Admission is checked BEFORE work starts
// ---------------------------------------------------------------------------

/// A ceiling that covers the implementation node and exactly ONE of the two
/// reviewers that follow it.
///
/// The arithmetic is stated here rather than derived inline because it is the
/// whole scenario: `impl` is admitted against its 120k estimate, SETTLES to
/// [`IMPL_SPEND`], and what is left over is enough for one 40k reviewer's
/// reservation and not for a second.
const CEILING: f64 = 200_000.0;
const IMPL_SPEND: u64 = 140_000;

/// **The load-bearing one.** A session admitted just under the ceiling runs to
/// completion; the NEXT one is refused.
///
/// The assertion that matters is what was NOT touched: nothing already running
/// is killed, cancelled or stopped when the budget runs out. A half-finished
/// implementation session is worse than no session at all, because someone then
/// has to work out which half happened.
#[tokio::test]
async fn an_admitted_session_runs_to_completion_and_the_next_one_is_refused() -> anyhow::Result<()>
{
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id = create_task_with_budget(
        &server,
        &temp.path().join("workspace"),
        Some(&CEILING.to_string()),
    )
    .await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(&http, &server, &token, &task_id, review_round_graph()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The implementation node was admitted and is in flight: its whole estimate
    // is reserved even though it has spent nothing yet.
    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(status_of(&graph, "impl"), "running", "{graph}");
    let impl_session = session_of(&graph, "impl");
    let snapshot = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(
        snapshot["reserved"],
        budget::role_estimate_tokens("implementation"),
        "an admitted session holds its whole reservation: {snapshot}"
    );

    // It finishes, having spent enough that only one reviewer will fit after it.
    server.report_usage(&impl_session, IMPL_SPEND - 1_000, 1_000).await;
    assert_eq!(
        submit_result(
            &http,
            &server,
            &token,
            &impl_session,
            json!({ "summary": "rotated the refresh token" })
        )
        .await?,
        StatusCode::OK
    );
    server.end_session(&impl_session, SessionStatus::Completed).await;

    // Now both reviewers become ready, and only one fits.
    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(
        status_of(&graph, "review-a"),
        "running",
        "the reviewer that fits must be admitted: {graph}"
    );
    assert_eq!(
        status_of(&graph, "review-b"),
        "deferred",
        "the reviewer that does not fit is DEFERRED, not failed and not silently \
         pending: {graph}"
    );
    assert!(
        !node(&graph, "review-b").as_object().expect("object").contains_key("sessionId"),
        "a refused node must not have been started at all: {graph}"
    );

    // NOTHING WAS KILLED MID-FLIGHT. The admitted reviewer is still running and
    // so was never cancelled to make room, and the implementation session that
    // already finished still reads `completed`.
    let review_session = session_of(&graph, "review-a");
    let live = server.session_status(&review_session).await;
    assert!(
        !matches!(live.as_str(), "failed" | "cancelled" | "stopped"),
        "an admitted session must run to completion, not be killed to make room: {live}"
    );
    assert_eq!(server.session_status(&impl_session).await, "completed");

    // And it does run to completion: the refusal did not poison it.
    server.report_usage(&review_session, 3_000, 400).await;
    assert_eq!(
        submit_result(
            &http,
            &server,
            &token,
            &review_session,
            json!({ "findings": [] })
        )
        .await?,
        StatusCode::OK
    );
    server.end_session(&review_session, SessionStatus::Completed).await;
    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(status_of(&graph, "review-a"), "succeeded", "{graph}");

    // The 429 shape, on the direct route: `{remaining, required}`.
    let (status, refusal) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "implementation", "prompt": "Start the next milestone." }),
    )
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refusal}");
    assert_eq!(refusal["error"], "budget_exhausted", "{refusal}");
    assert_eq!(
        refusal["required"],
        budget::role_estimate_tokens("implementation"),
        "{refusal}"
    );
    assert!(
        refusal["remaining"].as_f64().is_some(),
        "the refusal must carry the numbers, not only prose: {refusal}"
    );

    stop(server).await;
    Ok(())
}

/// `reserved` is released and settled to ACTUAL on completion, and a task whose
/// estimates all overshot can still admit work afterwards.
#[tokio::test]
async fn reserved_is_released_and_settled_to_actual_on_completion() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    // Enough for one implementation node and nothing else in flight beside it.
    let ceiling = budget::role_estimate_tokens("implementation") + 10_000.0;
    let task_id = create_task_with_budget(
        &server,
        &temp.path().join("workspace"),
        Some(&ceiling.to_string()),
    )
    .await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "implementation", "prompt": "Implement M2." }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let impl_session = body["id"].as_str().expect("session id").to_string();

    let snapshot = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(
        snapshot["reserved"],
        budget::role_estimate_tokens("implementation"),
        "{snapshot}"
    );
    assert_eq!(snapshot["spent"], 0.0, "{snapshot}");

    // While it is in flight there is no room for a reviewer: `remaining` alone
    // would say there is, and that is exactly the reading `reserved` exists to
    // correct.
    let (status, refusal) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "reviewer", "prompt": "Review it." }),
    )
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refusal}");
    assert_eq!(
        refusal["remaining"], ceiling,
        "nothing has been SPENT yet — the refusal is about the reservation: {refusal}"
    );
    assert_eq!(refusal["reserved"], snapshot["reserved"], "{refusal}");

    // The estimate overshot by a factor of forty. On completion the reservation
    // is released and the spend settles to what actually happened.
    server.report_usage(&impl_session, 2_500, 500).await;
    server.end_session(&impl_session, SessionStatus::Completed).await;

    let settled = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(settled["reserved"], 0.0, "{settled}");
    assert_eq!(settled["spent"], 3_000.0, "{settled}");
    assert_eq!(settled["remaining"], ceiling - 3_000.0, "{settled}");

    // And the freed headroom is real: the same reviewer is admitted now.
    let (status, body) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "reviewer", "prompt": "Review it." }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "an overshooting estimate that settled must free real headroom: {body}"
    );

    stop(server).await;
    Ok(())
}

/// `ask` consults the ceiling BEFORE a provider is reached.
///
/// The discriminator needs no stub and no mock: this server has no ask engine
/// installed, so an ask that gets PAST the budget check fails `503` on the
/// fan-out. A `429` therefore proves the refusal happened before any provider
/// was contacted, and the `503` control proves the check is not simply refusing
/// everything. By the time a provider has answered the money is spent, so
/// checking afterwards would be checking nothing.
#[tokio::test]
async fn an_ask_is_refused_before_a_provider_is_reached() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = Client::new();

    let ask = |task_id: String, token: String| {
        let http = http.clone();
        let url = server.api_url("/ask");
        async move {
            http.post(url)
                .header("Authorization", format!("AhSdkToken {token}"))
                .json(&json!({ "prompt": "Is the refresh-token rotation safe?" }))
                .send()
                .await
                .map(|response| (response.status(), task_id))
        }
    };

    // A ceiling far below one ask's estimate.
    let broke = create_task_with_budget(&server, &temp.path().join("broke"), Some("100")).await?;
    let (status, _) = ask(broke.clone(), server.manager_token(&broke)).await?;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "an ask that does not fit must be refused before the fan-out"
    );

    // The CONTROL: uncapped, so the same ask gets through the budget check and
    // fails on the absent engine instead. Without this the test above would
    // pass against a server that refused every ask for any reason.
    let funded = create_task_with_budget(&server, &temp.path().join("funded"), None).await?;
    let (status, _) = ask(funded.clone(), server.manager_token(&funded)).await?;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "an affordable ask must reach the fan-out, which this server does not have"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// A deferred node is excluded from the convergence gate
// ---------------------------------------------------------------------------

/// M16's rule, re-asserted at the path budget exhaustion actually takes.
///
/// Budget exhaustion arrives LATE in a long campaign — exactly when accepting a
/// thinner review is most tempting. This drives the deferral through the real
/// ledger rather than through a stubbed `AdmissionFunding`, so it pins the
/// production path.
///
/// It carries its own CONTROL below, because a gate that never converges would
/// pass this test while being no gate at all.
#[tokio::test]
async fn a_deferred_reviewer_is_excluded_from_the_convergence_gate() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id = create_task_with_budget(
        &server,
        &temp.path().join("workspace"),
        Some(&CEILING.to_string()),
    )
    .await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(&http, &server, &token, &task_id, review_round_graph()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let impl_session = session_of(&graph, "impl");
    server.report_usage(&impl_session, IMPL_SPEND - 1_000, 1_000).await;
    submit_result(
        &http,
        &server,
        &token,
        &impl_session,
        json!({ "summary": "rotated the refresh token" }),
    )
    .await?;
    server.end_session(&impl_session, SessionStatus::Completed).await;

    // One reviewer fits, one does not. The one that reports is CLEAN — so the
    // only thing standing between this round and convergence is the reviewer
    // the budget could not fund.
    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(status_of(&graph, "review-b"), "deferred", "{graph}");
    // THE MANAGER IS NOTIFIED, and notified with numbers it can act on. The
    // plan is the notification: a stateless Manager's first act on waking is
    // `readGraph`, so a second channel carrying this would be a second source of
    // truth that could disagree with the document the scheduler runs on.
    let deferral = node(&graph, "review-b")["reason"].as_str().unwrap_or_default().to_string();
    for expected in [
        &budget::role_estimate_tokens("reviewer").to_string(),
        "available",
        "feedback.ask",
    ] {
        assert!(
            deferral.contains(expected),
            "the deferral must tell the Manager what it would take and where to get it \
             ('{expected}' missing): {deferral}"
        );
    }
    let review_session = session_of(&graph, "review-a");
    submit_result(
        &http,
        &server,
        &token,
        &review_session,
        json!({ "findings": [] }),
    )
    .await?;
    server.end_session(&review_session, SessionStatus::Completed).await;

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let gate = &graph["convergence"];
    assert_eq!(
        gate["cleanReviewers"], 1,
        "the deferred reviewer must not be counted clean: {gate}"
    );
    assert_eq!(
        gate["converged"], false,
        "budget exhaustion must not buy a clean round: {gate}"
    );
    assert_eq!(gate["stalled"], true, "{gate}");
    assert_eq!(
        gate["uncountedReviewers"].as_array().expect("list").len(),
        1,
        "{gate}"
    );
    assert!(
        gate["reason"].as_str().unwrap_or_default().contains("deferred"),
        "the reason must name the deferral: {gate}"
    );

    stop(server).await;
    Ok(())
}

/// The CONTROL for the test above: the same round, a ceiling that covers both
/// reviewers, and it converges.
#[tokio::test]
async fn the_same_round_converges_when_the_ceiling_covers_both_reviewers() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id =
        create_task_with_budget(&server, &temp.path().join("workspace"), Some("1000000")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(&http, &server, &token, &task_id, review_round_graph()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let impl_session = session_of(&graph, "impl");
    submit_result(
        &http,
        &server,
        &token,
        &impl_session,
        json!({ "summary": "rotated the refresh token" }),
    )
    .await?;
    server.end_session(&impl_session, SessionStatus::Completed).await;

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    for reviewer in ["review-a", "review-b"] {
        assert_eq!(status_of(&graph, reviewer), "running", "{graph}");
        let session = session_of(&graph, reviewer);
        submit_result(&http, &server, &token, &session, json!({ "findings": [] })).await?;
        server.end_session(&session, SessionStatus::Completed).await;
    }

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let gate = &graph["convergence"];
    assert_eq!(gate["cleanReviewers"], 2, "{gate}");
    assert_eq!(gate["converged"], true, "{gate}");
    assert_eq!(gate["stalled"], false, "{gate}");

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The two defects inherited from M16's verification pass
// ---------------------------------------------------------------------------

/// INHERITED FROM M16 — a SPAWN failure is not a FUNDING failure.
///
/// `advance_graph` routed a node whose `create_sub_session` ERRORED to
/// `mark_deferred`, contradicting the comment beside it claiming it went through
/// the same `onFailure` table. The consequence is the one that matters: a node
/// declaring the default `onFailure: fail` did NOT halt the graph, so a halt
/// became a silent continue and the recorded reason said "unfunded" when the
/// budget had nothing to do with it.
///
/// Driven entirely through the public API: `review-a`'s prompt is nothing but
/// its dependency's `summary`, and `impl` reports an empty one — so the rendered
/// prompt is empty and `create_sub_session` refuses it with `400`. The task is
/// UNCAPPED, so no reading of the budget can explain this node's fate.
#[tokio::test]
async fn a_spawn_failure_halts_the_graph_rather_than_being_called_unfunded() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id = create_task_with_budget(&server, &temp.path().join("workspace"), None).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "nodes": [
                { "id": "impl", "role": "implementation", "prompt": "Implement M2." },
                {
                    "id": "review-a", "role": "reviewer",
                    "prompt": "{{ inputs.impl.summary }}",
                    "dependsOn": ["impl"]
                },
                {
                    "id": "review-b", "role": "reviewer",
                    "prompt": "Review {{ inputs.impl.summary }} for security.",
                    "dependsOn": ["impl"]
                }
            ]
        }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let impl_session = session_of(&graph, "impl");
    submit_result(
        &http,
        &server,
        &token,
        &impl_session,
        json!({ "summary": "" }),
    )
    .await?;
    server.end_session(&impl_session, SessionStatus::Completed).await;

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(
        status_of(&graph, "review-a"),
        "failed",
        "a node that could not be STARTED is a node failure, not an unfunded one: {graph}"
    );
    assert_ne!(
        status_of(&graph, "review-a"),
        "deferred",
        "`deferred` means unfunded, and only unfunded: {graph}"
    );
    assert!(
        graph["halted"].is_string(),
        "onFailure defaults to `fail`, which HALTS admission: {graph}"
    );
    assert!(
        graph["halted"].as_str().unwrap_or_default().contains("review-a"),
        "the halt must name the node that caused it: {graph}"
    );
    // The halt is real: the sibling reviewer was not started either.
    assert_eq!(
        status_of(&graph, "review-b"),
        "pending",
        "a halted graph admits nothing new: {graph}"
    );

    stop(server).await;
    Ok(())
}

/// INHERITED FROM M16 — a `deferred` node reaches its dependents, and a graph
/// that cannot proceed reports itself stalled.
///
/// M16's own reproduction, driven through the real ledger: `impl` succeeds,
/// `review-a` is deferred for want of budget, and `decide` depends on
/// `review-a`. Before the fix nothing was admitted, `decide` stayed `pending`
/// forever, and the gate reported `converged=false stalled=false` — which reads
/// to a Manager as "still working".
#[tokio::test]
async fn a_deferred_node_reaches_its_dependents_and_the_gate_stalls() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    // Room for the implementation node and nothing after it.
    let ceiling = budget::role_estimate_tokens("implementation") + 1_000.0;
    let task_id = create_task_with_budget(
        &server,
        &temp.path().join("workspace"),
        Some(&ceiling.to_string()),
    )
    .await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "nodes": [
                { "id": "impl", "role": "implementation", "prompt": "Implement M2." },
                {
                    "id": "review-a", "role": "reviewer",
                    "prompt": "Review {{ inputs.impl.summary }}.",
                    "dependsOn": ["impl"]
                },
                {
                    "id": "decide", "role": "supervisor",
                    "prompt": "Decide on {{ inputs.review-a.verdict }}.",
                    "dependsOn": ["review-a"]
                }
            ]
        }),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    let impl_session = session_of(&graph, "impl");
    // Spend the whole estimate, so there is genuinely nothing left.
    server.report_usage(&impl_session, ceiling as u64, 0).await;
    submit_result(
        &http,
        &server,
        &token,
        &impl_session,
        json!({ "summary": "rotated the refresh token" }),
    )
    .await?;
    server.end_session(&impl_session, SessionStatus::Completed).await;

    let graph = read_graph(&http, &server, &token, &task_id).await?;
    assert_eq!(status_of(&graph, "review-a"), "deferred", "{graph}");
    assert_eq!(
        status_of(&graph, "decide"),
        "deferred",
        "a dependent of an unfunded node must not sit `pending` forever: {graph}"
    );
    assert!(
        node(&graph, "decide")["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("review-a"),
        "the dependent's reason must name what blocked it: {graph}"
    );
    let gate = &graph["convergence"];
    assert_eq!(gate["converged"], false, "{gate}");
    assert_eq!(
        gate["stalled"], true,
        "a graph that can never proceed must report itself stalled: {gate}"
    );
    assert!(
        gate["reason"].as_str().unwrap_or_default().contains("deferred"),
        "and it must say why: {gate}"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The envelope: no SDK route raises the ceiling
// ---------------------------------------------------------------------------

/// The ceiling is set at task creation and NOTHING in the SDK moves it.
///
/// Asserted as three explicit refusals rather than as the absence of a setter,
/// because an absent route is a thing a later author adds without noticing what
/// it means, while three refusals are three tests they have to delete.
#[tokio::test]
async fn no_sdk_route_raises_the_ceiling() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id =
        create_task_with_budget(&server, &temp.path().join("workspace"), Some("100000")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    // 1. There is no writing verb on the budget endpoint itself.
    for method in [Method::PUT, Method::POST, Method::PATCH, Method::DELETE] {
        let response = http
            .request(
                method.clone(),
                server.api_url(&format!("/tasks/{task_id}/budget")),
            )
            .header("Authorization", format!("AhSdkToken {token}"))
            .json(&json!({ "total": 10_000_000 }))
            .send()
            .await?;
        assert!(
            response.status().is_client_error(),
            "{method} on /budget must be refused, got {}",
            response.status()
        );
        assert_ne!(response.status(), StatusCode::OK);
    }

    // 2. A sub-session may not carry a ceiling label — which would otherwise
    //    RAISE the task's budget, since the ceiling is read off session labels.
    for key in ["agentHarbor.budgetTotal", "agentHarborBudgetTotal"] {
        let (status, body) = spawn_session(
            &http,
            &server,
            &token,
            &task_id,
            json!({
                "role": "reviewer",
                "prompt": "Review the diff.",
                "labels": { key: "999999999" }
            }),
        )
        .await?;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "a sub-session naming '{key}' must be refused, got {body}"
        );
        assert!(
            body["detail"].as_str().unwrap_or_default().contains(key),
            "the refusal must NAME the knob that was reached for: {body}"
        );
    }

    // 3. A graph node may not name a budget, the same way it may not name an
    //    agent, a model or an executor.
    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "nodes": [{
                "id": "impl", "role": "implementation", "prompt": "go",
                "budget": { "total": 10_000_000 }
            }]
        }),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "graph_node_names_infrastructure", "{body}");
    assert!(
        body["detail"].as_str().unwrap_or_default().contains("budget"),
        "{body}"
    );

    // And after all of that, the ceiling is exactly what task creation set.
    let budget = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(budget["total"], 100_000.0, "{budget}");

    stop(server).await;
    Ok(())
}

/// SECURITY: a spawned session cannot rewrite its own spend.
///
/// An ask carries its charge as a LABEL, because a browser fan-out reports no
/// token counts. A spawner chooses its child's labels — so if that label were
/// honoured on any session, a prompt-injected Manager could stamp a NEGATIVE
/// one on an ordinary sub-session and inflate the task's headroom outright,
/// which is strictly worse than merely under-reporting: it manufactures budget
/// that was never authorized.
///
/// Two things stop it and both are asserted: the label is only read on the `ask`
/// role, which `validate_sub_session_role` will not mint, and a charge is
/// floored at zero.
#[tokio::test]
async fn a_spawned_session_cannot_rewrite_its_own_spend() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let task_id =
        create_task_with_budget(&server, &temp.path().join("workspace"), Some("200000")).await?;
    let token = server.manager_token(&task_id);
    let http = Client::new();

    let (status, body) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "role": "reviewer",
            "prompt": "Review the diff.",
            "labels": { "ask.budgetTokens": "-1000000" }
        }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let budget = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(
        budget["spent"], 0.0,
        "a session cannot credit itself spend it never made: {budget}"
    );
    assert_eq!(
        budget["remaining"], 200_000.0,
        "the ceiling's headroom must be exactly what creation set: {budget}"
    );
    assert_eq!(
        budget["reserved"],
        budget::role_estimate_tokens("reviewer"),
        "and it still holds its own reservation: {budget}"
    );

    // The role that WOULD be believed cannot be minted at all.
    let (status, body) = spawn_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "ask", "prompt": "Ask something." }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "'ask' is a server-written role, not a spawnable one: {body}"
    );

    stop(server).await;
    Ok(())
}

/// A ceiling that cannot be read is refused AT CREATION.
///
/// Silently ignoring it would tell a caller who asked for a bound that they had
/// one, and they would find out otherwise only when the run cost more than they
/// authorized.
#[tokio::test]
async fn an_unusable_ceiling_is_refused_at_task_creation() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;

    for bad in ["lots", "-5"] {
        let created =
            create_task_with_budget(&server, &temp.path().join(bad.trim_matches('-')), Some(bad))
                .await;
        assert!(
            created.is_err(),
            "a ceiling of '{bad}' must be refused rather than ignored"
        );
    }

    stop(server).await;
    Ok(())
}
