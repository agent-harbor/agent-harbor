// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A branched session enters the task's envelope like any other — M35.
//!
//! `POST /api/v1/sessions/{id}/branch` was built to fork a session for a HUMAN
//! inspecting a timeline. M34 routed reviewer creation onto it, which is the
//! right endpoint — it materialises a distinct workspace and starts the process
//! there rather than briefing it — but the endpoint had never been given the
//! obligations of a caller that ADMITS WORK into a task:
//!
//! 1. it took no admission lock and consulted no spend ceiling, so the ceiling
//!    was enforced for `spawnSession` work and silently not enforced for
//!    branched work (M17, M27);
//! 2. it ran `parent.session.agent`, so a loop whose `--agent` differed from its
//!    task's would silently review as the TASK's agent — the silent-default
//!    mechanism M14 and M22 closed, on a path neither swept.
//!
//! ## Everything here is driven on the WIRE, deliberately
//!
//! Every request below is raw JSON rather than a typed struct literal. That is
//! what lets this file compile and run against the PRE-FIX server, which is the
//! only way a security test proves anything: a test that could not be built
//! before the fix cannot be shown to fail before the fix, and M21's verification
//! is the standing reminder that a security test passing under the old rule
//! proves nothing at all.
//!
//! ## No provider is reached and no agent is mocked
//!
//! The server runs with read-only dependencies, so nothing executes a session.
//! Sessions are driven by pushing the status and `turn_complete` EVENTS a real
//! executor pushes — the same seam `sdk_budget.rs` uses (campaign test policy,
//! M14). Assertions read `GET /tasks/{tid}/budget`, the session record and the
//! refusal bodies; never transcript prose.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    BudgetUnit, CreateSnapshotRequest, CreateTaskRequest, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionEvent, SessionStatus, TaskBudget,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, budget, dependencies::DefaultServerDependencies, models::SessionStore,
    sdk_auth::SdkTokenIssuer,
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

    async fn end_session(&self, session_id: &str, status: SessionStatus) {
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::status(status, chrono::Utc::now().timestamp_millis() as u64),
            )
            .await
            .expect("push terminal session status");
    }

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

/// A task whose root session's workspace is a real directory a snapshot can be
/// taken of, plus the ceiling it was created with.
///
/// Returns `(task_id, root_session_id)`. The root session is the one
/// `branchSession` must fork: its workspace IS the task's, so the snapshot
/// belongs to it and `resolve_branch_snapshot` will accept it.
async fn create_task(
    server: &RunningServer,
    workspace: &Path,
    ceiling: Option<f64>,
) -> anyhow::Result<(String, String)> {
    std::fs::create_dir_all(workspace)?;
    std::fs::write(workspace.join("tree.txt"), "the campaign checkout\n")?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let created = client.create_task(&task_request(workspace, ceiling)).await?;
    let root = created.session_ids.first().cloned().expect("a task has a root session");
    Ok((created.task_id, root))
}

/// The root session holds its whole reservation while it sits `queued`, and the
/// read-only test server runs no executor — so every figure below would be
/// measured against a session that never runs. In a real deployment that
/// session is the Manager and its reservation is correct; here it is settled so
/// the assertions are about the branches the test drives.
async fn settle_root_session(server: &RunningServer, root_session_id: &str) {
    server.end_session(root_session_id, SessionStatus::Completed).await;
}

fn task_request(workspace: &Path, ceiling: Option<f64>) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: ceiling.map(|total| TaskBudget {
            unit: BudgetUnit::Tokens,
            total,
        }),
        org_id: None,
        project_id: None,
        prompt: "a campaign whose reviewers are branched".to_string(),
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
        // The TASK's agent is Claude. Every branch below that names an agent
        // names `codex` instead, so "the branch ran what it named" and "the
        // branch ran what its parent was running" are distinguishable — which
        // is the whole of the second security case.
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

/// Take the ONE snapshot a round's branches all fork from, as
/// `ah snapshot create --session <parent>` does.
async fn snapshot_for(
    server: &RunningServer,
    session_id: &str,
    name: &str,
) -> anyhow::Result<String> {
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let snapshot = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.to_string()),
            branch_id: None,
            name: Some(name.to_string()),
        })
        .await?;
    Ok(snapshot.id)
}

/// `POST /sessions/{id}/branch` as a LOOP: a task-scoped SDK token.
async fn branch_as_loop(
    http: &Client,
    server: &RunningServer,
    token: &str,
    parent_session_id: &str,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .post(server.api_url(&format!("/sessions/{parent_session_id}/branch")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    Ok((
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    ))
}

/// `POST /sessions/{id}/branch` as a HUMAN: ordinary REST authority, no SDK
/// token. This is the case the endpoint was built for.
async fn branch_as_human(
    http: &Client,
    server: &RunningServer,
    parent_session_id: &str,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .post(server.api_url(&format!("/sessions/{parent_session_id}/branch")))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    Ok((
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    ))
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

/// The session record, read from the API rather than inferred from a prompt.
async fn read_session(
    http: &Client,
    server: &RunningServer,
    session_id: &str,
) -> anyhow::Result<Value> {
    let response = http.get(server.api_url(&format!("/sessions/{session_id}"))).send().await?;
    let status = response.status();
    let text = response.text().await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "GET /sessions failed {status}: {text}"
    );
    Ok(serde_json::from_str(&text)?)
}

/// What agent a session record says it runs.
fn agent_of(session: &Value) -> String {
    session["agent"]["agent"]["software"]
        .as_str()
        .unwrap_or_else(|| panic!("a session record names its agent: {session}"))
        .to_ascii_lowercase()
}

// ---------------------------------------------------------------------------
// SECURITY: the ceiling
// ---------------------------------------------------------------------------

/// **SECURITY.** A branched session is refused when the task's ceiling has no
/// room.
///
/// PRE-FIX this FAILS at the first `assert_eq!`: branching consulted no budget
/// at all, so the refused branch was created with `201 Created` and the
/// campaign's ceiling was enforced for `spawnSession` work and not for branched
/// work.
///
/// The control matters as much as the refusal: the same request against an
/// uncapped task must SUCCEED, or a server that refused every branch for any
/// reason would pass the first half.
#[tokio::test]
async fn a_branched_session_is_refused_when_the_ceiling_has_no_room() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = Client::new();

    // Room for a reviewer's 40k estimate minus one token: nothing has been
    // SPENT, so only an admission check can produce a refusal here.
    let ceiling = budget::role_estimate_tokens("reviewer") - 1.0;
    let (task_id, root) = create_task(&server, &temp.path().join("broke"), Some(ceiling)).await?;
    settle_root_session(&server, &root).await;
    let token = server.manager_token(&task_id);
    let snapshot = snapshot_for(&server, &root, "review-round-1").await?;

    let (status, refusal) = branch_as_loop(
        &http,
        &server,
        &token,
        &root,
        json!({
            "snapshotId": snapshot,
            "name": "review-M0-reviewer-1",
            "injectedMessage": "Review M0.",
            "role": "reviewer",
            "agent": "codex"
        }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "a branch that does not fit the ceiling must be refused, not created: {refusal}"
    );
    assert_eq!(refusal["error"], "budget_exhausted", "{refusal}");
    assert_eq!(
        refusal["required"],
        budget::role_estimate_tokens("reviewer"),
        "the refusal must carry the numbers, not only prose: {refusal}"
    );

    // AND NOTHING WAS STARTED. A refusal that had already materialised the
    // child's workspace and written its session row would be a refusal in name
    // only, which is why admission runs before `materialize_snapshot`.
    let sessions: Value = http
        .get(server.api_url(&format!("/tasks/{task_id}/sessions")))
        .send()
        .await?
        .json()
        .await?;
    let listed = sessions["sessions"].as_array().cloned().unwrap_or_default();
    assert_eq!(
        listed.len(),
        1,
        "a refused branch must not have created a session: {sessions}"
    );

    // THE CONTROL: the identical request against an uncapped task is admitted.
    let (funded_task, funded_root) =
        create_task(&server, &temp.path().join("funded"), None).await?;
    settle_root_session(&server, &funded_root).await;
    let funded_token = server.manager_token(&funded_task);
    let funded_snapshot = snapshot_for(&server, &funded_root, "review-round-1").await?;
    let (status, body) = branch_as_loop(
        &http,
        &server,
        &funded_token,
        &funded_root,
        json!({
            "snapshotId": funded_snapshot,
            "name": "review-M0-reviewer-1",
            "injectedMessage": "Review M0.",
            "role": "reviewer",
            "agent": "codex"
        }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "an affordable branch must still be created: {body}"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// SECURITY: the agent
// ---------------------------------------------------------------------------

/// **SECURITY.** A branch that names no agent is refused rather than resolving
/// to its parent's.
///
/// PRE-FIX this FAILS at the first `assert_eq!`: the branch was created `201`
/// running `parent.session.agent`. That agrees with `--agent` for `ah implement`
/// today, which is exactly what made it invisible — a loop whose `--agent`
/// differed from its task's would have reviewed as the TASK's agent with every
/// assertion about the documents still passing.
///
/// The task is created with CLAUDE and the branch that does name one names
/// CODEX, so "ran what it named" and "ran what its parent was running" are
/// different observations rather than the same one.
#[tokio::test]
async fn a_branch_naming_no_agent_is_refused_rather_than_inheriting_its_parents()
-> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = Client::new();

    let (task_id, root) = create_task(&server, &temp.path().join("workspace"), None).await?;
    settle_root_session(&server, &root).await;
    let token = server.manager_token(&task_id);

    // The parent really is running Claude, so there IS something to inherit.
    assert_eq!(
        agent_of(&read_session(&http, &server, &root).await?),
        "claude"
    );

    let unnamed = snapshot_for(&server, &root, "unnamed-agent").await?;
    let (status, refusal) = branch_as_loop(
        &http,
        &server,
        &token,
        &root,
        json!({
            "snapshotId": unnamed,
            "name": "review-M0-reviewer-1",
            "injectedMessage": "Review M0.",
            "role": "reviewer"
        }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a branch naming no agent must be REFUSED, not resolved to its parent's: {refusal}"
    );
    let detail = refusal["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("names no agent"),
        "the refusal must say what was missing: {refusal}"
    );

    // A branch that names no ROLE is refused too: the ceiling is checked
    // against the role's estimate, so a branch without one could only be
    // admitted against a number nobody chose.
    let roleless = snapshot_for(&server, &root, "unnamed-role").await?;
    let (status, refusal) = branch_as_loop(
        &http,
        &server,
        &token,
        &root,
        json!({
            "snapshotId": roleless,
            "name": "review-M0-reviewer-1",
            "injectedMessage": "Review M0.",
            "agent": "codex"
        }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a branch admitting work must name its role: {refusal}"
    );
    assert!(
        refusal["detail"].as_str().unwrap_or_default().contains("role"),
        "{refusal}"
    );

    // THE CONTROL, and the positive half of the milestone: a branch that DOES
    // name an agent runs THAT agent, not its parent's.
    let named = snapshot_for(&server, &root, "named-agent").await?;
    let (status, body) = branch_as_loop(
        &http,
        &server,
        &token,
        &root,
        json!({
            "snapshotId": named,
            "name": "review-M0-reviewer-1",
            "injectedMessage": "Review M0.",
            "role": "reviewer",
            "agent": "codex"
        }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let child_id = body["id"].as_str().expect("child session id").to_string();
    let child = read_session(&http, &server, &child_id).await?;
    assert_eq!(
        agent_of(&child),
        "codex",
        "a branch that named `codex` must not run its parent's Claude: {child}"
    );
    // And the role it declared is on the record, which is what the budget
    // reserves against.
    assert_eq!(
        child["task"]["labels"]["sdk.role"], "reviewer",
        "the branched session must carry the role it was admitted as: {child}"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The branched reviewer is inside the campaign's reported spend
// ---------------------------------------------------------------------------

/// A branched reviewer's RESERVATION and its SPEND both appear in
/// `GET /tasks/{tid}/budget`.
///
/// PRE-FIX this FAILS on `reserved`. The `spent` half passed even then — the
/// child was inserted against the parent's task, so its event log was folded in
/// — but it was folded in as role `unknown`, held NO reservation while it ran,
/// and therefore could not stop anything from starting beside it. A campaign
/// whose reported spend arrives only after the work is finished is a campaign
/// whose ceiling cannot refuse anything, which is why the in-flight figure is
/// the assertion and the settled one is the corroboration.
#[tokio::test]
async fn a_branched_reviewers_spend_appears_in_the_task_budget() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = Client::new();

    let (task_id, root) =
        create_task(&server, &temp.path().join("workspace"), Some(500_000.0)).await?;
    settle_root_session(&server, &root).await;
    let token = server.manager_token(&task_id);
    let snapshot = snapshot_for(&server, &root, "review-round-1").await?;

    let before = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(before["reserved"], 0.0, "{before}");

    let (status, body) = branch_as_loop(
        &http,
        &server,
        &token,
        &root,
        json!({
            "snapshotId": snapshot,
            "name": "review-M0-reviewer-1",
            "injectedMessage": "Review M0.",
            "role": "reviewer",
            "agent": "codex",
            "metadata": { "milestoneId": "M0", "reviewer": 1 },
            "outputSchema": { "type": "object", "required": ["findings"] }
        }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let child_id = body["id"].as_str().expect("child session id").to_string();

    // The rest of the envelope reached the child's record, not just the role:
    // `metadata` is the caller's own bookkeeping and `outputSchema` is the shape
    // `submitResult` will hold it to. Before M35 the request could not carry
    // either, so an isolated reviewer could not be given a declared shape at all
    // and a round's reports were prose again.
    let child = read_session(&http, &server, &child_id).await?;
    let labels = &child["task"]["labels"];
    assert!(
        labels["sdk.metadata"].as_str().unwrap_or_default().contains("M0"),
        "the branch's metadata must reach the child's record: {child}"
    );
    assert!(
        labels["sdk.outputSchema"].as_str().unwrap_or_default().contains("findings"),
        "the branch's declared result shape must reach the child's record: {child}"
    );

    // IN FLIGHT: the branch holds its whole reservation, exactly as a spawned
    // reviewer does. This is the figure that lets the ceiling refuse the NEXT
    // thing, and it is the one branching had no way to produce.
    let inflight = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(
        inflight["reserved"],
        budget::role_estimate_tokens("reviewer"),
        "an admitted branch holds its whole reservation: {inflight}"
    );

    // SETTLED: the reservation is released and the spend is what the turns
    // reported.
    server.report_usage(&child_id, 9_000, 1_000).await;
    server.end_session(&child_id, SessionStatus::Completed).await;
    let settled = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(settled["reserved"], 0.0, "{settled}");
    assert_eq!(
        settled["spent"], 10_000.0,
        "a campaign's reported spend must include the work its branches did: {settled}"
    );
    assert_eq!(settled["breakdown"]["sessions"], 10_000.0, "{settled}");

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The race M27 closed for `spawnSession`, which branching escaped
// ---------------------------------------------------------------------------

/// Two concurrent branch requests against a ceiling with room for ONE admit at
/// most one.
///
/// PRE-FIX this FAILS with two `201`s: the branch path took no admission lock,
/// so the unsafe read-snapshot / create-session interleaving M27 closed for
/// `spawnSession` was wide open on the route a review round actually uses —
/// where N reviewers are branched at once by construction.
///
/// "At most one" rather than "exactly one" is deliberate and is the same bound
/// `spawnSession` carries: the lock is in-process, so a horizontally scaled
/// deployment can still over-admit by one reservation per racing process. What
/// this pins is that ONE process serving one task cannot.
#[tokio::test]
async fn two_concurrent_branches_against_room_for_one_admit_at_most_one() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = Client::new();

    // Room for one reviewer and a little change — never two.
    let ceiling = budget::role_estimate_tokens("reviewer") + 1_000.0;
    let (task_id, root) =
        create_task(&server, &temp.path().join("workspace"), Some(ceiling)).await?;
    settle_root_session(&server, &root).await;
    let token = server.manager_token(&task_id);
    let snapshot = snapshot_for(&server, &root, "review-round-1").await?;

    let request = |reviewer: u32| {
        let http = http.clone();
        let url = server.api_url(&format!("/sessions/{root}/branch"));
        let token = token.clone();
        let snapshot = snapshot.clone();
        async move {
            let response = http
                .post(url)
                .header("Authorization", format!("AhSdkToken {token}"))
                .json(&json!({
                    "snapshotId": snapshot,
                    "name": format!("review-M0-reviewer-{reviewer}"),
                    "injectedMessage": "Review M0.",
                    "role": "reviewer",
                    "agent": "codex"
                }))
                .send()
                .await
                .expect("branch request");
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            (status, text)
        }
    };

    let (first, second) = tokio::join!(request(1), request(2));
    let admitted = [&first, &second]
        .iter()
        .filter(|(status, _)| *status == StatusCode::CREATED)
        .count();
    assert!(
        admitted <= 1,
        "two concurrent branches against room for one must admit at most one, \
         admitted {admitted}: {first:?} / {second:?}"
    );
    assert!(
        [&first, &second]
            .iter()
            .any(|(status, _)| *status == StatusCode::TOO_MANY_REQUESTS),
        "the branch that did not fit must be refused with the budget's own status: \
         {first:?} / {second:?}"
    );

    // And the ledger agrees with the responses: exactly one reservation is held.
    let snapshot_after = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(
        snapshot_after["reserved"],
        budget::role_estimate_tokens("reviewer"),
        "exactly one branch may hold a reservation: {snapshot_after}"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The case the endpoint was BUILT for, which must not be broken
// ---------------------------------------------------------------------------

/// A human forking a session timeline still succeeds without naming a role and
/// without the ceiling being able to refuse it.
///
/// This passes BEFORE the fix and must keep passing after it — it is the case
/// the endpoint was BUILT for, and the milestone is about giving a second caller
/// its obligations, not about making the first caller carry them. The task's
/// ceiling here has no room for so much as a reviewer; a `spawnSession` or an
/// admitted branch is refused outright at it (the two SECURITY cases above), and
/// the human fork is still created, because it is not admitting work into the
/// task — it is opening a fork of a timeline someone is inspecting.
///
/// **What this deliberately does NOT assert, and why.** `reserved` is DERIVED
/// from every non-terminal session in the task, so the fork — which is queued,
/// and will really run — shows up in it at the "unknown role" estimate. That is
/// [`budget::snapshot`]'s pre-existing rule for any session without an
/// `sdk.role` label and it reads the same before and after M35; asserting
/// `reserved == 0` here would be asserting that a session which is going to
/// spend tokens is free. What M35 owes the human case is that ADMISSION cannot
/// refuse it, which is what is asserted.
#[tokio::test]
async fn a_human_forking_a_timeline_needs_no_role_and_is_not_refused_by_the_ceiling()
-> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = Client::new();

    let ceiling = budget::role_estimate_tokens("reviewer") - 1.0;
    let (task_id, root) =
        create_task(&server, &temp.path().join("workspace"), Some(ceiling)).await?;
    settle_root_session(&server, &root).await;
    let token = server.manager_token(&task_id);
    let snapshot = snapshot_for(&server, &root, "a-moment-someone-scrubbed-to").await?;

    let (status, body) = branch_as_human(
        &http,
        &server,
        &root,
        json!({
            "snapshotId": snapshot,
            "name": "what-if-we-had-done-it-differently",
            "injectedMessage": "try the other approach"
        }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "the job this endpoint was built for must still work: {body}"
    );
    let child_id = body["id"].as_str().expect("child session id").to_string();

    // It continues the timeline it forked, which includes the agent whose
    // timeline it is. That is not a silent default — it is what forking a
    // timeline means.
    let child = read_session(&http, &server, &child_id).await?;
    assert_eq!(agent_of(&child), "claude", "{child}");

    // AND THE CEILING NEVER GOT TO REFUSE IT. The task is already past the
    // point where an admitted branch is refused, and nothing was charged for
    // the fork itself: `spent` is still zero because a fork spends when it runs,
    // not when it is opened.
    let after = read_budget(&http, &server, &token, &task_id).await?;
    assert_eq!(after["spent"], 0.0, "{after}");
    assert_eq!(after["total"], ceiling, "{after}");

    // And a SECOND fork is created at the same exhausted ceiling — so the first
    // one's existence did not turn the endpoint's original job into something
    // the budget can switch off.
    let again = snapshot_for(&server, &root, "another-what-if").await?;
    let (status, body) = branch_as_human(
        &http,
        &server,
        &root,
        json!({ "snapshotId": again, "name": "and-another-thing" }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "a timeline fork must never be refused for want of budget: {body}"
    );

    // The other half of "do not break it": the workspace really was
    // materialised, so this is a working fork rather than a row that merely got
    // written.
    let workspace = body["workspaceMount"].as_str().expect("workspaceMount");
    assert!(
        std::path::Path::new(workspace).join("tree.txt").exists(),
        "a timeline fork must still materialise its workspace: {workspace}"
    );

    // And a human fork that names envelope fields is REFUSED rather than having
    // them dropped: silently ignoring a named `agent` would run the parent's
    // agent while the caller asked for another, which is the defect this
    // milestone closes one route over.
    let ignored = snapshot_for(&server, &root, "human-naming-an-agent").await?;
    let (status, refusal) = branch_as_human(
        &http,
        &server,
        &root,
        json!({
            "snapshotId": ignored,
            "name": "human-with-an-agent",
            "agent": "codex"
        }),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
    assert!(
        refusal["detail"].as_str().unwrap_or_default().contains("agent"),
        "the refusal must name the field it would otherwise have ignored: {refusal}"
    );

    stop(server).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// SECURITY: the server-owned launch and workspace labels
// ---------------------------------------------------------------------------

/// **SECURITY.** `ah.launch.*` / `ah.workspace.*` are the daemon's own record
/// of a sub-session's launch (its launch-envelope slot) and of the workspace it
/// provisioned (path, cleanup token, requested branch). No route that turns a
/// caller's labels into a session's accepts one — `POST /tasks` and
/// `POST /sessions` answer `400` — and a branch, admitted as work or forked by
/// a human, never inherits its parent's workspace record: the child works in a
/// copy of its own, and the parent's cleanup token on the child would let
/// releasing the child destroy the parent's tree. The parent's launch slot IS
/// kept: the fork continues the parent's conversation under the same account.
#[tokio::test]
async fn no_route_accepts_and_no_branch_inherits_a_server_owned_workspace_label()
-> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let http = Client::new();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    std::fs::write(workspace.join("tree.txt"), "the campaign checkout\n")?;

    // POST /tasks with a launch label: the multi-tenant refusal and the
    // envelope validation would both be bypassed if this were accepted.
    for (key, value) in [
        (
            "ah.launch.args",
            r#"["--no-sandbox","--home-isolation","host"]"#,
        ),
        ("ah.launch.slot", "security"),
        ("ah.workspace.requestedBranch", "--upload-pack=touch /tmp/x"),
    ] {
        let mut body = serde_json::to_value(task_request(&workspace, None))?;
        body["labels"] = json!({ key: value });
        let response = http.post(server.api_url("/tasks")).json(&body).send().await?;
        let status = response.status();
        let text = response.text().await?;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "POST /tasks with {key}: {text}"
        );
        assert!(text.contains(key), "the refusal names {key}: {text}");
    }

    // POST /sessions with a workspace label.
    let response = http
        .post(server.api_url("/sessions"))
        .json(&json!({
            "prompt": "a session that claims a workspace it was never given",
            "labels": { "ah.workspace.cleanupToken": "someone-elses-token" },
        }))
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "POST /sessions: {text}");

    // A parent that the DAEMON gave a workspace record and a launch slot.
    let (task_id, root) = create_task(&server, &workspace, None).await?;
    let mut parent = server.session_store.get_session(&root).await?.expect("the root session");
    for (key, value) in [
        ("ah.workspace.state", "ready"),
        ("ah.workspace.path", "/the/parents/worktree"),
        ("ah.workspace.cleanupToken", "the-parents-token"),
        ("ah.workspace.requestedBranch", "ah-review/parent"),
        ("ah.launch.slot", "security"),
        ("review.focus", "security"),
    ] {
        parent.session.task.labels.insert(key.to_string(), value.to_string());
    }
    server.session_store.update_session(&root, &parent).await?;
    let token = server.manager_token(&task_id);

    let human = snapshot_for(&server, &root, "a-human-fork").await?;
    let (status, forked) = branch_as_human(
        &http,
        &server,
        &root,
        json!({ "snapshotId": human, "name": "what-if" }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{forked}");
    let work = snapshot_for(&server, &root, "a-reviewer-branch").await?;
    let (status, admitted) = branch_as_loop(
        &http,
        &server,
        &token,
        &root,
        json!({ "snapshotId": work, "role": "reviewer", "agent": "codex" }),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{admitted}");

    for child in [&forked, &admitted] {
        let id = child["id"].as_str().expect("child session id");
        let record = read_session(&http, &server, id).await?;
        let labels = record["task"]["labels"].as_object().cloned().unwrap_or_default();
        assert!(
            !labels.keys().any(|key| key.starts_with("ah.workspace.")),
            "a branch must not inherit its parent's workspace record: {labels:?}"
        );
        assert_eq!(
            labels.get("ah.launch.slot"),
            Some(&json!("security")),
            "{labels:?}"
        );
        assert_eq!(
            labels.get("review.focus"),
            Some(&json!("security")),
            "{labels:?}"
        );
    }

    stop(server).await;
    Ok(())
}
