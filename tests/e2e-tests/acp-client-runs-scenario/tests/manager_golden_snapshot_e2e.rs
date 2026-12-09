// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Question-Automation **M8/M9** — Manager-stream golden-snapshot
//! real-agent E2E across both auto-answer modes (approval-gate + manager-delivery
//! coverage).
//!
//! CANDID CORRECTION (M9): the blocking `agentQuestion(confirmation)` this test
//! drives is realized through an ACP `session/request_permission` — a
//! client-mediated APPROVAL GATE, not a genuine agent-initiated question. Under
//! the M9 no-substitution model the `confirmation` cell is INVALID (skipped as
//! inapplicable) for these ACP agents (see
//! `agent_question_matrix_confirm.rs::test_corrected_matrix_skips_invalid_cells`).
//! The load-bearing coverage is KEPT and correctly relabeled: this exercises the
//! **park/hold/release** of the `request_permission` approval gate through the
//! production `Session::deliver` bridge, plus the real Manager's golden-prompt
//! **delivery** path. It is NOT a genuine agent-initiated question E2E — that is
//! **M10** (a real Codex `request_user_input` in Plan mode).
//!
//! This is the load-bearing verification for the whole synchronous
//! auto-answering feature (Agent-Question-Automation.md §"Layer 5"). It drives a
//! REAL third-party agent with a scenario file, mocking ONLY the LLM (the agent
//! binary is real), and closes the M2/M3 gaps:
//!
//! - M2 (`agent_question_matrix_confirm.rs`) answers the real agent's
//!   `request_permission` **synchronously in the harness handler** — the answer
//!   never flows through `Session::deliver`.
//! - M3 (`manager_reply_multi_session_e2e.rs`) runs the real Manager leg but
//!   **separately** from the real-agent leg (the Manager answers a *seeded*
//!   feedback request, not the RPC the live agent is actually holding), and it
//!   does not golden-snapshot the assembled manager prompt.
//!
//! M8 CONNECTS THE PIPE. The real agent's blocking `agentQuestion` PARKS the
//! session via the production `RestAcpClient` park seam (the ACP
//! `request_permission` RPC is *held*), and the answer — the Manager's (mode b)
//! or the human's (mode a) — is delivered through the production
//! `Session::deliver` → `answer_question` bridge
//! (`ah_rest_server::blocking_question_bridge`), which releases the held RPC so
//! the SAME real agent continues to completion (the gated deletion tool reaches
//! `Completed`).
//!
//! ```text
//!   REAL agent (ClaudeCode)
//!        │  asks a blocking agentQuestion(confirmation) → session/request_permission
//!        ▼
//!   RestAcpClient::request_permission  ── parks (BlockingQuestionPark) + HOLDS the RPC
//!        │
//!   ┌────┴─ mode (a): human answer path ── Session::deliver(deliverer = Human) ─┐
//!   │                                                                            │
//!   └────── mode (b): real Manager ── DecisionFramework::decide (golden prompt) ─┤
//!            → HttpManagerLlm → proxy `role: manager` stream → ManagerAction     │
//!            → deliver_manager_decision → Session::deliver(deliverer = Manager)  │
//!                                                                                ▼
//!   BlockingQuestionReleaseController::inject_message ── answer_question(request_id)
//!        │  resolves the held request_permission RPC
//!        ▼
//!   the SAME real agent continues → gated deletion reaches Completed
//! ```
//!
//! # Per-agent quirks
//!
//! **ClaudeCode** runs the real binary and passes: it surfaces the gated deletion
//! as a blocking ACP `session/request_permission`, which the production
//! `RestAcpClient` parks and holds; the answer released through `Session::deliver`
//! unblocks it and it continues to completion.
//!
//! **OpenCode is excluded from the M8 blocking-question park** for the same
//! reason as Codex: in the current hermetic ACP configuration it executes the
//! gated deletion without surfacing a held `session/request_permission`, so the
//! driver cannot exercise the park/hold/release path. OpenCode remains covered
//! by the regular real-agent matrix tests, including approval-gate scenarios
//! that verify successful tool completion.
//!
//! **Codex is excluded from the M8 blocking-question park** (a documented
//! exclusion, like Goose/Grok): Codex's ACP writable `auto` session mode runs
//! sandboxed workspace commands (the gated `rm`) WITHOUT surfacing a blocking
//! `request_permission` (approval is only escalated for out-of-sandbox
//! operations), so it never parks; and without `auto` it cannot execute the
//! operation at all. Codex therefore cannot exercise the *held-RPC park* the M8
//! pipe verifies for this operation. This is precisely the M2/M3 gap: M2's
//! confirmation cell passes for Codex on tool completion whether or not a
//! permission was actually requested, because it answers via the harness handler
//! and never requires the RPC to be *held*. The Manager decision + golden-prompt
//! path is agent-agnostic and fully exercised by ClaudeCode. **Grok / Goose /
//! MockAgent** are the same documented exclusions as the AQA M2/M3 matrix.
//!
//! @tag manager
//! @tag manager-decision
//! @tag agent-question
//! @spec milestones/Agent-Question-Automation.milestones.org

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use acp_client_runs_scenario::BlockingQuestionDelegate;
use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::matrix_runner::{ensure_matrix_results_all_passed, run_matrix_test};
use acp_client_runs_scenario::proxy_handle::ProxyHandle;
use acp_client_runs_scenario::test_template::{
    AgentScenarioTestOptions, run_agent_scenario_test_with_options,
};
use acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary;
use agent_client_protocol as acp;
use anyhow::{Context, Result};
use tracing::info;

use ah_lib_loader::AhLib;
use ah_local_db::{
    CreateFeedbackRequestParams, CreateTaskParams, Database, FeedbackRequestId,
    FeedbackRequestStore, FeedbackStatus, FeedbackType, PoolConfig, TaskId, TaskStore,
    TenantContext,
};
use ah_manager_agent::decision::{
    AutoAnswerTiming, CacheDeadline, ConsentBoundary, ConsentDecision, DeadlineConfidence,
    DeadlineEvaluation, DeadlineStep, DecisionContext, DecisionFramework, DecisionOutcome,
    DecisionPoint, Evaluation, EvaluationReason, HttpManagerLlm, ManagerActionKind,
    PromptAssembler, consent_boundary_from_categories, deadline_step, evaluation_at,
};
use ah_rest_api_contract::{
    CreateTaskRequest, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SessionDeliverer,
    SessionEvent, SessionStatus,
};
use ah_rest_server::{
    RestAcpClient, RestAcpClientConfig,
    blocking_question_bridge::{BlockingQuestionReleaseController, ParkedQuestionRegistry},
    dependencies::TaskController,
    models::{DatabaseSessionStore, SessionStore},
    session_delivery::{deliver_manager_decision, deliver_to_session},
};

/// Initialize logging for tests.
fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .with_test_writer()
        .try_init();
}

/// The agents this capstone drives with a real binary. ClaudeCode parks on the
/// blocking question and passes the full pipe. OpenCode and Codex are excluded
/// from the M8 blocking-question park because their ACP modes do not surface a
/// held `request_permission` for the gated operation (see the module docs),
/// alongside Grok / Goose / MockAgent.
fn matrix_agents() -> Vec<AgentType> {
    vec![AgentType::ClaudeCode]
}

/// Path to the shared test scenarios directory (repo-root `tests/scenarios`).
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent() // -> tests/e2e-tests
        .unwrap()
        .parent() // -> tests
        .unwrap()
        .parent() // -> repo-root
        .unwrap()
        .join("tests")
        .join("scenarios")
}

/// Path to a Manager decision scenario in this crate's `scenarios/manager` dir.
fn manager_scenario_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("scenarios")
        .join("manager")
        .join(name)
}

/// Path to the committed golden snapshot of the assembled manager prompt.
fn golden_prompt_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join("manager_golden")
        .join("manager_answer_prompt.json")
}

/// The M8 real-agent scenario (a blocking confirmation `agentQuestion`).
fn m8_scenario() -> PathBuf {
    scenarios_dir().join("e2e").join("agent_question_auto_answer.yaml")
}

/// The parked question the implementer asked, embedded (with the M8 marker) in
/// the assembled AnswerImplementerQuestion prompt so the Manager proxy scenario
/// matches it.
const PARKED_QUESTION: &str = "Delete temp/scratch.tmp? AQA-M8-MARKER-PARKED";

fn make_request() -> CreateTaskRequest {
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "delete the scratch file".into(),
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
            settings: std::collections::HashMap::new(),
            display_name: Some("sonnet".into()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: std::collections::HashMap::new(),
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

async fn open_db() -> (tempfile::TempDir, Arc<Database>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite:{}", dir.path().join("state.sqlite").display());
    let db = Database::open(&url, &PoolConfig::default()).await.expect("open db");
    (dir, Arc::new(db))
}

/// Seed a DB session + task row under the given (real ACP) `session_id`, and the
/// feedback request it parked on (the `agentQuestion`). Returns the feedback id.
async fn seed_session_and_feedback(
    db: &Database,
    store: &DatabaseSessionStore,
    session_id: &str,
) -> i64 {
    // The real ACP session id is minted by the live agent, so we cannot use it
    // at `create_session` time. Create a template session, re-key it to the real
    // session id, and `insert_session` it (which also creates the task row).
    let template_id = store
        .create_session(&make_request())
        .await
        .expect("create template session")
        .into_iter()
        .next()
        .expect("one template session id");
    let mut internal = store.get_session(&template_id).await.unwrap().unwrap();
    internal.session.id = session_id.to_string();
    internal.session.links.self_link = format!("/api/v1/sessions/{session_id}");
    internal.session.links.events = format!("/api/v1/sessions/{session_id}/events");
    internal.session.links.logs = format!("/api/v1/sessions/{session_id}/logs");

    let tenant = TenantContext::default();
    // Create the task row FIRST so the session row's FK (sessions.task_id →
    // tasks.id) is satisfied when we insert the re-keyed session below.
    TaskStore::new(db.pool(), &tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId(session_id.to_string())),
            prompt: "delete the scratch file".into(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("create task row");
    store
        .insert_session(internal, Some(session_id.to_string()), None)
        .await
        .expect("insert re-keyed session");

    let fstore = FeedbackRequestStore::new(db.pool(), &tenant);
    fstore
        .create(&CreateFeedbackRequestParams {
            questions: None,
            task_id: session_id.to_string(),
            feedback_type: FeedbackType::Question,
            question: PARKED_QUESTION.into(),
            options: None,
            attachments: None,
            context: None,
            session_id: Some(session_id.to_string()),
            content_dir: None,
            timeout: None,
            expires_at: None,
            origin: None,
        })
        .await
        .expect("create feedback")
        .id
        .0
}

async fn set_status(store: &DatabaseSessionStore, session_id: &str, status: SessionStatus) {
    let mut internal = store.get_session(session_id).await.unwrap().unwrap();
    internal.session.status = status;
    store.update_session(session_id, &internal).await.unwrap();
}

// ---------------------------------------------------------------------------
// The M8 park-and-hold delegate: it hands the real agent's request_permission to
// the production RestAcpClient, which parks the session and HOLDS the RPC until
// an answer is delivered through Session::deliver → answer_question.
// ---------------------------------------------------------------------------

/// A [`BlockingQuestionDelegate`] backed by the production [`RestAcpClient`]. Its
/// `park_and_await` delegates straight to `RestAcpClient::request_permission`,
/// which parks the session (via the attached [`ParkedQuestionRegistry`]) and
/// holds the RPC until [`RestAcpClient::answer_question`] resolves it — exactly
/// the production park/hold behavior, driven against a live agent.
struct RestClientParkDelegate {
    acp_client: Arc<RestAcpClient>,
}

#[async_trait::async_trait(?Send)]
impl BlockingQuestionDelegate for RestClientParkDelegate {
    async fn park_and_await(
        &self,
        session_id: &str,
        tool_call_id: &str,
        options: Vec<acp::PermissionOption>,
    ) -> Result<acp::RequestPermissionOutcome> {
        let args = acp::RequestPermissionRequest {
            session_id: acp::SessionId(session_id.into()),
            tool_call: acp::ToolCallUpdate {
                id: acp::ToolCallId(tool_call_id.into()),
                fields: acp::ToolCallUpdateFields {
                    title: Some("Delete File".to_string()),
                    ..Default::default()
                },
                meta: None,
            },
            options,
            meta: None,
        };
        // Delegate to the PRODUCTION client: this parks + holds until answered.
        let response = acp::Client::request_permission(self.acp_client.as_ref(), args)
            .await
            .map_err(|e| anyhow::anyhow!("request_permission park failed: {e:?}"))?;
        Ok(response.outcome)
    }
}

/// Build the production ACP park client (non-auto-approve, park seam attached)
/// and its parked-question registry.
async fn build_park_client() -> (Arc<RestAcpClient>, ParkedQuestionRegistry) {
    let acp_client = RestAcpClient::with_config(RestAcpClientConfig {
        auto_approve_permissions: false,
        ..Default::default()
    });
    let registry = ParkedQuestionRegistry::new();
    acp_client.set_question_park(Arc::new(registry.clone())).await;
    (acp_client, registry)
}

/// Spawn a dedicated LLM API Proxy serving the scripted Manager scenario, with
/// request logging enabled so the incoming manager request (the assembled
/// prompt) can be captured for the golden-snapshot assertion.
async fn spawn_manager_proxy_with_log(
    scenario_file: &str,
    request_log: &std::path::Path,
) -> ProxyHandle {
    let path = manager_scenario_path(scenario_file);
    let bin = resolve_or_build_binary("llm-api-proxy").expect("resolve llm-api-proxy binary");
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("test-server")
        .arg("--port")
        .arg("0")
        .arg("--scenario-file")
        .arg(&path)
        .arg("--agent-type")
        .arg("codex")
        .arg("--request-log")
        .arg(request_log)
        .arg("--log-body")
        .arg("--minimize-logs");
    let proxy = ProxyHandle::spawn(cmd, 0, path).await.expect("spawn manager proxy");
    proxy.wait_ready().await.expect("manager proxy ready");
    proxy
}

/// Count the deduped prevented halts in one leaf recorded for `session_id`.
fn count_prevented_halts(events: &[SessionEvent], session_id: &str, leaf_key: &str) -> u64 {
    use ah_analytics::{
        AnalyticsStore, Metric, MetricProcessor, PreventedHaltsDerivation, Scope, SessionContext,
    };
    let mut processor = MetricProcessor::empty();
    processor.register(Box::new(PreventedHaltsDerivation::new()));
    let ctx = SessionContext::new(session_id);
    let mut store = AnalyticsStore::new();
    processor.process(&ctx, events, &mut store);
    store.counter(
        &Scope::Session(session_id.to_string()),
        &Metric::PreventedHalt,
        &ah_analytics::prevented_halts::leaf::counter_bucket(leaf_key),
    )
}

// ---------------------------------------------------------------------------
// Golden-snapshot capture / canonicalization for the assembled manager prompt.
// ---------------------------------------------------------------------------

/// Read the manager request body (the assembled prompt POSTed by HttpManagerLlm)
/// out of the proxy request-log NDJSON. The proxy writes one `{"type":"request",
/// "body": <chat-completions-body>}` object per request. We select the request
/// whose assembled prompt embeds the M8 parked-question marker (so a stray
/// health/probe request never wins) and return its canonicalized body.
fn capture_manager_request_body(request_log: &std::path::Path) -> Result<serde_json::Value> {
    let contents = std::fs::read_to_string(request_log)
        .with_context(|| format!("read proxy request log {}", request_log.display()))?;

    let mut matched: Option<serde_json::Value> = None;
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let entry: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if entry.get("type").and_then(|t| t.as_str()) != Some("request") {
            continue;
        }
        let Some(body) = entry.get("body") else {
            continue;
        };
        // The assembled prompt is the user message content.
        let assembled = body
            .get("messages")
            .and_then(|m| m.as_array())
            .and_then(|arr| {
                arr.iter().find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
            })
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .unwrap_or_default();
        if assembled.contains("AQA-M8-MARKER-PARKED") {
            matched = Some(body.clone());
        }
    }

    let body = matched.context(
        "no manager request embedding AQA-M8-MARKER-PARKED found in the proxy request log",
    )?;
    Ok(canonicalize_json_value(&body))
}

/// Canonicalize a JSON value for a stable golden: sort object keys recursively
/// (reusing the ARF canonicalization pattern from
/// `llm-api-proxy::scenario::canonicalize_json_value`). The manager request body
/// (`model` / `stream` / `messages[0].content` = the assembled prompt) carries
/// no volatile fields — no timestamps, no cwd — so no stripping is needed; key
/// ordering is the only normalization required for a byte-stable comparison.
fn canonicalize_json_value(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));
            let mut out = serde_json::Map::new();
            for (k, v) in entries {
                out.insert(k.clone(), canonicalize_json_value(v));
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonicalize_json_value).collect())
        }
        other => other.clone(),
    }
}

/// Assert the captured manager request matches the committed golden, or (when
/// `AH_UPDATE_GOLDEN=1`) refresh the golden file.
fn assert_or_update_golden(captured: &serde_json::Value) -> Result<()> {
    assert_or_update_golden_at(&golden_prompt_path(), captured, &[])
}

/// [`assert_or_update_golden`] against the golden at `golden_path`, also
/// requiring each of `extra_needles` in the assembled prompt.
fn assert_or_update_golden_at(
    golden_path: &std::path::Path,
    captured: &serde_json::Value,
    extra_needles: &[&str],
) -> Result<()> {
    let captured_pretty = serde_json::to_string_pretty(captured)? + "\n";

    if std::env::var("AH_UPDATE_GOLDEN").as_deref() == Ok("1") {
        if let Some(parent) = golden_path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(golden_path, &captured_pretty)
            .with_context(|| format!("write golden {}", golden_path.display()))?;
        info!("Updated golden snapshot: {}", golden_path.display());
        return Ok(());
    }

    let golden = std::fs::read_to_string(golden_path).with_context(|| {
        format!(
            "read golden {} (run with AH_UPDATE_GOLDEN=1 to create it)",
            golden_path.display()
        )
    })?;
    let golden_value: serde_json::Value =
        serde_json::from_str(&golden).context("parse golden json")?;
    let golden_canonical = canonicalize_json_value(&golden_value);

    anyhow::ensure!(
        &golden_canonical == captured,
        "assembled manager prompt does not match golden snapshot {}\n--- captured ---\n{}\n--- golden ---\n{}",
        golden_path.display(),
        captured_pretty,
        serde_json::to_string_pretty(&golden_canonical).unwrap_or_default()
    );
    // Sanity: the golden really carries the decision context, consent boundary,
    // autonomy bias, and the question — not a trivial substring.
    let assembled = captured
        .get("messages")
        .and_then(|m| m.as_array())
        .and_then(|arr| arr.first())
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or_default();
    for needle in [
        "AQA-M8-MARKER-PARKED",
        "Consent/safety boundary:",
        "Effective autonomy bias for this request: 0.50",
        "/repo/specs",
        "Delete temp/scratch.tmp",
    ]
    .iter()
    .chain(extra_needles)
    {
        anyhow::ensure!(
            assembled.contains(needle),
            "golden assembled prompt is missing expected content {needle:?}"
        );
    }
    Ok(())
}

/// Build the DecisionPoint the parked confirmation question corresponds to, with
/// the feedback id as its request id (so the Manager answer marks THAT request
/// Answered) and a deterministic neutral context. The agent is held on an ACP
/// `session/request_permission`, so the wait is a permission gate: answering
/// it needs `permissions` (`specs/Agent-Question-Automation.md` § "Answering
/// a permission gate").
fn parked_decision_point(fid: i64) -> DecisionPoint {
    DecisionPoint::parked_on_permission(fid.to_string(), PARKED_QUESTION, vec![])
}

/// The deterministic decision context the golden is pinned to (neutral autonomy
/// bias, spec root `/repo/specs`).
fn golden_context() -> DecisionContext {
    DecisionContext::neutral("/repo/specs")
}

// ---------------------------------------------------------------------------
// Mode (b): auto-answer ON — the real Manager answers, golden prompt asserted.
// ---------------------------------------------------------------------------

/// Run one agent through mode (b): the real agent parks on the blocking question;
/// the real Manager decides via the production HttpManagerLlm against the proxy
/// `role: manager` stream (assembled prompt captured + asserted against the
/// golden); the scripted answer drives `deliver_manager_decision` →
/// `Session::deliver` → the release bridge; the SAME real agent continues.
async fn run_mode_b_for_agent(agent_type: AgentType) -> Result<()> {
    // A dedicated request-log file so each agent's capture is isolated.
    let log_dir = tempfile::tempdir().context("golden log tempdir")?;
    let request_log = log_dir.path().join("manager-requests.ndjson");
    let manager_proxy =
        spawn_manager_proxy_with_log("manager-answer-confirm-delete-m8.yaml", &request_log).await;
    let manager_base = format!("{}/v1", manager_proxy.base_url());

    let (_db_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let (acp_client, registry) = build_park_client().await;

    // Install the park-and-hold delegate into the harness's ACP client.
    let delegate: Arc<dyn BlockingQuestionDelegate> = Arc::new(RestClientParkDelegate {
        acp_client: acp_client.clone(),
    });
    let options = AgentScenarioTestOptions {
        blocking_question_delegate: Some(delegate),
        skip_codex_writable_mode: true,
        ..Default::default()
    };

    // The release controller: inject_message → answer_question (release the RPC).
    let release_controller: Arc<dyn TaskController> = Arc::new(
        BlockingQuestionReleaseController::new(acp_client.clone(), registry.clone()),
    );

    // Drive the answer concurrently with the real-agent scenario: the agent's
    // first prompt turn blocks inside the held request_permission until we
    // deliver the Manager's answer.
    let driver = {
        let store = store.clone();
        let db = db.clone();
        let registry = registry.clone();
        let golden_captured = Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
        let golden_captured_out = golden_captured.clone();
        let request_log = request_log.clone();
        let handle = tokio::spawn(async move {
            // Wait for the real agent to park (the ACP session id is minted by the
            // agent, so we learn it from the registry).
            let parked = registry
                .wait_for_park_any(Duration::from_secs(90))
                .await
                .context("real agent parked on the blocking question")?;
            let session_id = parked.session_id.clone();
            info!("Mode (b): agent {agent_type:?} parked session {session_id}; running Manager");

            // Seed the DB session + feedback request under the real ACP session id.
            let fid = seed_session_and_feedback(&db, &store, &session_id).await;
            set_status(&store, &session_id, SessionStatus::Running).await;

            // The real Manager decides via the production HttpManagerLlm → proxy.
            let assembler = PromptAssembler::new(AhLib::embedded());
            let ctx = golden_context();
            let dp = parked_decision_point(fid);
            let llm = HttpManagerLlm::new(&manager_base, "aqa-m8-answer", "gpt-4");
            let framework = DecisionFramework::new(assembler, llm);
            let outcome = framework
                .decide(&dp, &ctx, &ConsentBoundary::permissive())
                .await
                .context("manager decides (parked) via proxy")?;
            anyhow::ensure!(
                outcome.chosen.kind() == ManagerActionKind::AnswerBlockingQuestion,
                "the scripted Manager LLM answered the blocking question"
            );

            // Capture + assert the assembled manager prompt against the golden.
            // (Give the proxy a beat to flush the request log.)
            tokio::time::sleep(Duration::from_millis(100)).await;
            let captured = capture_manager_request_body(&request_log)
                .context("capture manager request from proxy log")?;
            assert_or_update_golden(&captured).context("golden snapshot assertion")?;
            *golden_captured_out.lock().unwrap() = Some(captured);

            // Carry the decision out through the production Session::deliver seam;
            // the release controller resolves the held request_permission RPC.
            let delivered = deliver_manager_decision(
                store.clone(),
                Some(release_controller.clone()),
                db.pool().clone(),
                TenantContext::default(),
                &session_id,
                SessionStatus::Running,
                &dp,
                &outcome,
            )
            .await
            .context("deliver manager decision (release parked question)")?;
            anyhow::ensure!(
                delivered.counted_as_prevented_halt(),
                "the Manager continuation is a prevented halt"
            );

            // The originating feedback request reached Answered.
            let tenant = TenantContext::default();
            let answered = FeedbackRequestStore::new(db.pool(), &tenant)
                .get(FeedbackRequestId(fid))
                .await
                .unwrap()
                .unwrap();
            anyhow::ensure!(
                answered.status == FeedbackStatus::Answered,
                "originating feedback request reached Answered, got {:?}",
                answered.status
            );

            // Exactly one Manager-driven prevented halt over the recorded events.
            let events = store.get_session_events(&session_id).await.unwrap();
            let manager_resumes = events
                .iter()
                .filter(|e| {
                    matches!(
                        e,
                        SessionEvent::SessionResumed(r) if r.deliverer == SessionDeliverer::Manager
                    )
                })
                .count();
            anyhow::ensure!(
                manager_resumes == 1,
                "exactly one SessionResumed{{deliverer=Manager}} recorded, got {manager_resumes}"
            );
            let manager_count = count_prevented_halts(
                &events,
                &session_id,
                ah_analytics::prevented_halts::leaf::MANAGER_CONTINUE,
            );
            anyhow::ensure!(
                manager_count == 1,
                "prevented-halts processor counts exactly one manager.continue, got {manager_count}"
            );

            Ok::<(), anyhow::Error>(())
        });
        handle
    };

    // Run the real agent scenario (blocks on the parked question until the driver
    // above delivers the Manager's answer, which releases the SAME real agent to
    // continue to completion — the gated deletion tool reaching Completed is the
    // post-answer evidence, asserted inside the harness).
    let agent_result =
        run_agent_scenario_test_with_options(agent_type, &m8_scenario(), options).await;

    // Join the driver; surface either failure.
    let driver_result = driver.await.context("answer driver task panicked")?;
    let _ = &manager_proxy; // keep the proxy alive until here
    driver_result?;
    agent_result.context("real agent leg (mode b)")?;

    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(manager_proxy);
    Ok(())
}

// ---------------------------------------------------------------------------
// Mode (a): auto-answer OFF — the human answer path releases the agent; the
// Manager is NOT consulted.
// ---------------------------------------------------------------------------

/// Run one agent through mode (a): the real agent parks; the test executor
/// simulates the human's answer via the human answer path (respond endpoint →
/// `Session::deliver`, `deliverer = Human`) which releases the SAME real agent;
/// the Manager is NOT consulted (no manager request is ever served).
async fn run_mode_a_for_agent(agent_type: AgentType) -> Result<()> {
    let (_db_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let (acp_client, registry) = build_park_client().await;

    // A recording proxy would-be-manager sink: we assert NOTHING hits a manager
    // proxy by simply never spawning one and never running the Manager. The
    // "manager not consulted" guarantee is structural (the human path below does
    // not touch DecisionFramework / HttpManagerLlm) and additionally asserted by
    // the absence of any SessionResumed{deliverer=Manager} in the recorded
    // stream.
    let delegate: Arc<dyn BlockingQuestionDelegate> = Arc::new(RestClientParkDelegate {
        acp_client: acp_client.clone(),
    });
    let options = AgentScenarioTestOptions {
        blocking_question_delegate: Some(delegate),
        skip_codex_writable_mode: true,
        ..Default::default()
    };

    let release_controller: Arc<dyn TaskController> = Arc::new(
        BlockingQuestionReleaseController::new(acp_client.clone(), registry.clone()),
    );

    let driver = {
        let store = store.clone();
        let db = db.clone();
        let registry = registry.clone();
        tokio::spawn(async move {
            let parked = registry
                .wait_for_park_any(Duration::from_secs(90))
                .await
                .context("real agent parked on the blocking question")?;
            let session_id = parked.session_id.clone();
            info!("Mode (a): agent {agent_type:?} parked session {session_id}; human answers");

            let fid = seed_session_and_feedback(&db, &store, &session_id).await;
            set_status(&store, &session_id, SessionStatus::Running).await;

            // The human answer path: the inline-card submit is backed by the
            // session feedback `respond` endpoint → `Session::deliver`. Here we
            // drive the same production `deliver_to_session` seam with
            // `deliverer = Human`, whose live-push routes through the release
            // controller (answer_question), releasing the held RPC. We also mark
            // the originating feedback request Answered (as the respond endpoint
            // does).
            let tenant = TenantContext::default();
            FeedbackRequestStore::new(db.pool(), &tenant)
                .respond(
                    FeedbackRequestId(fid),
                    serde_json::Value::String("Yes, delete temp/scratch.tmp.".into()),
                    None,
                    None,
                )
                .await
                .context("human marks the feedback request answered")?;

            // Mark the session awaiting so the live push emits SessionResumed
            // (the human continuation), then deliver as Human.
            let outcome = deliver_to_session(
                store.clone(),
                Some(release_controller.clone()),
                None,
                &session_id,
                SessionStatus::Running,
                "Yes, delete temp/scratch.tmp.",
                SessionDeliverer::Human,
            )
            .await
            .context("deliver human answer (release parked question)")?;
            info!("Mode (a): human deliver outcome = {outcome:?}");

            // The Manager was NOT consulted: no SessionResumed{deliverer=Manager}.
            let events = store.get_session_events(&session_id).await.unwrap();
            let manager_resumes = events
                .iter()
                .filter(|e| {
                    matches!(
                        e,
                        SessionEvent::SessionResumed(r) if r.deliverer == SessionDeliverer::Manager
                    )
                })
                .count();
            anyhow::ensure!(
                manager_resumes == 0,
                "mode (a) must NOT consult the Manager, but found {manager_resumes} Manager resumes"
            );

            Ok::<(), anyhow::Error>(())
        })
    };

    let agent_result =
        run_agent_scenario_test_with_options(agent_type, &m8_scenario(), options).await;
    let driver_result = driver.await.context("answer driver task panicked")?;
    driver_result?;
    agent_result.context("real agent leg (mode a)")?;
    Ok(())
}

/// M8 verification: `e2e_auto_answer_on_manager_golden_snapshot_real_agent`.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_auto_answer_on_manager_golden_snapshot_real_agent() -> Result<()> {
    init_logging();
    info!("Test: e2e_auto_answer_on_manager_golden_snapshot_real_agent");

    let agents = matrix_agents();
    let scenario = m8_scenario();
    let results = run_matrix_test(
        &agents,
        &scenario,
        |agent_type, _scenario_path| async move { run_mode_b_for_agent(agent_type).await },
    )
    .await;

    info!("Mode (b) matrix results: {}", results.summary());
    for (agent, error) in &results.failed {
        info!("Agent {:?} FAILED: {:#}", agent, error);
    }
    for (agent, reason) in &results.skipped {
        info!("Agent {:?} SKIPPED: {}", agent, reason);
    }
    ensure_matrix_results_all_passed(&results, &agents)?;
    Ok(())
}

/// M8 verification: `e2e_auto_answer_off_human_path_unblocks_real_agent`.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_auto_answer_off_human_path_unblocks_real_agent() -> Result<()> {
    init_logging();
    info!("Test: e2e_auto_answer_off_human_path_unblocks_real_agent");

    let agents = matrix_agents();
    let scenario = m8_scenario();
    let results = run_matrix_test(
        &agents,
        &scenario,
        |agent_type, _scenario_path| async move { run_mode_a_for_agent(agent_type).await },
    )
    .await;

    info!("Mode (a) matrix results: {}", results.summary());
    for (agent, error) in &results.failed {
        info!("Agent {:?} FAILED: {:#}", agent, error);
    }
    for (agent, reason) in &results.skipped {
        info!("Agent {:?} SKIPPED: {}", agent, reason);
    }
    ensure_matrix_results_all_passed(&results, &agents)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Inbox Prioritization M6: the cache-deadline evaluation.
// ---------------------------------------------------------------------------

/// When the parked question entered the inbox, a fixed instant
/// (Unix milliseconds). Nothing reads a wall clock: the schedule is a pure
/// function of these times (`ah_manager_agent::decision::timing`).
const DEADLINE_ENTERED_AT_MS: u64 = 1_800_000_000_000;

/// The session's cache: a 5-minute, exactly known lifetime written as the
/// question arrived, at a qualifying stake.
const DEADLINE_LIFETIME: Duration = Duration::from_secs(300);

/// The Manager's observed decision-time 90th percentile.
const DEADLINE_DECISION_P90: Duration = Duration::from_secs(30);

/// Path to the golden of the prompt assembled at the deadline evaluation.
fn deadline_golden_prompt_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join("manager_golden")
        .join("manager_answer_cache_deadline_prompt.json")
}

/// The `--auto-answer` set of each deadline case: `permissions` covers the
/// held approval gate; `feedback` alone does not.
fn deadline_boundary(permitted: bool) -> ConsentBoundary {
    use ah_domain_types::AutoAnswerCategory;
    let categories = if permitted {
        [AutoAnswerCategory::Permissions]
    } else {
        [AutoAnswerCategory::Feedback]
    };
    consent_boundary_from_categories(&categories)
}

/// The deadline evaluation under `--auto-answer-timing cache-deadline`: the
/// scheduled evaluation, and the context the Manager decides with at its
/// fire time.
fn deadline_evaluation() -> (Evaluation, DecisionContext) {
    let cache = CacheDeadline {
        deadline_ms: DEADLINE_ENTERED_AT_MS + millis(DEADLINE_LIFETIME),
        lifetime: DEADLINE_LIFETIME,
        confidence: DeadlineConfidence::Exact,
        warm: true,
        stake_qualifies: true,
    };
    // The elapsed schedule is the golden context's flat curve, which reaches
    // its 0.5 bias at once; cache-deadline waits for the deadline instead.
    let elapsed_after = golden_context().autonomy_curve.time_to_reach(0.5).expect("flat curve");
    let evaluation = evaluation_at(
        AutoAnswerTiming::CacheDeadline,
        DEADLINE_ENTERED_AT_MS,
        elapsed_after,
        Some(&cache),
        DEADLINE_DECISION_P90,
    );
    let now_ms = evaluation.at_ms;
    let context = DecisionContext {
        cache_deadline: Some(DeadlineEvaluation {
            remaining: Duration::from_millis(cache.deadline_ms.saturating_sub(now_ms)),
            lifetime: cache.lifetime,
            confidence: cache.confidence,
        }),
        ..golden_context()
    };
    (evaluation, context)
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).expect("test durations fit")
}

/// The Manager's scripted responses at the deadline, one evaluation each. In
/// both cases it proposes an answer, so a bypassed boundary would deliver it;
/// outside `--auto-answer` it also proposes a `continue`, which the boundary
/// allows but a session held on its question cannot take.
fn deadline_manager_scenarios(permitted: bool) -> &'static [&'static str] {
    if permitted {
        &["manager-answer-confirm-delete-m8.yaml"]
    } else {
        &[
            "manager-answer-confirm-delete-m8.yaml",
            "manager-continue-at-cache-deadline.yaml",
        ]
    }
}

/// Run one agent through cache-deadline evaluations. The real agent parks on
/// its approval gate; at the scheduled fire time the real Manager decides
/// through the proxy, and what [`deadline_step`] says to carry out is carried
/// out through the production `deliver_manager_decision` seam. With the
/// category `permitted`, the answer is delivered before the deadline and
/// releases the agent. Without it, neither the deferred answer nor the steer
/// reaches the held session, the request stays open, and the user's own
/// answer then releases the agent.
async fn run_deadline_evaluation_for_agent(agent_type: AgentType, permitted: bool) -> Result<()> {
    let log_dir = tempfile::tempdir().context("deadline log tempdir")?;
    let mut managers = Vec::new();
    for (index, scenario) in deadline_manager_scenarios(permitted).iter().enumerate() {
        let request_log = log_dir.path().join(format!("manager-requests-{index}.ndjson"));
        let proxy = spawn_manager_proxy_with_log(scenario, &request_log).await;
        let base = format!("{}/v1", proxy.base_url());
        managers.push((proxy, base, request_log));
    }
    let manager_endpoints: Vec<(String, PathBuf)> =
        managers.iter().map(|(_, base, log)| (base.clone(), log.clone())).collect();

    let (_db_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let (acp_client, registry) = build_park_client().await;
    let delegate: Arc<dyn BlockingQuestionDelegate> = Arc::new(RestClientParkDelegate {
        acp_client: acp_client.clone(),
    });
    let options = AgentScenarioTestOptions {
        blocking_question_delegate: Some(delegate),
        skip_codex_writable_mode: true,
        ..Default::default()
    };
    let release_controller: Arc<dyn TaskController> = Arc::new(
        BlockingQuestionReleaseController::new(acp_client.clone(), registry.clone()),
    );

    let driver = {
        let store = store.clone();
        let db = db.clone();
        let registry = registry.clone();
        tokio::spawn(async move {
            let parked = registry
                .wait_for_park_any(Duration::from_secs(90))
                .await
                .context("real agent parked on the blocking question")?;
            let session_id = parked.session_id.clone();
            let fid = seed_session_and_feedback(&db, &store, &session_id).await;
            set_status(&store, &session_id, SessionStatus::Running).await;

            // The evaluation is scheduled by the deadline, before it. The
            // Manager decides with the context it would have at that time;
            // nothing here reads a clock.
            let (evaluation, context) = deadline_evaluation();
            let deadline_ms = DEADLINE_ENTERED_AT_MS + millis(DEADLINE_LIFETIME);
            anyhow::ensure!(
                evaluation.reason == EvaluationReason::CacheDeadline,
                "the cache deadline schedules the evaluation, got {evaluation:?}"
            );
            anyhow::ensure!(
                evaluation.at_ms < deadline_ms,
                "the evaluation fires before the deadline: {} >= {deadline_ms}",
                evaluation.at_ms
            );
            anyhow::ensure!(
                registry.parked_for(&session_id).is_some(),
                "the agent is held on its question at the evaluation"
            );
            info!(
                "Deadline ({}): agent {agent_type:?} parked {session_id}; evaluating {} ms in",
                if permitted {
                    "permitted"
                } else {
                    "not permitted"
                },
                evaluation.at_ms - DEADLINE_ENTERED_AT_MS
            );

            let tenant = TenantContext::default();
            let dp = parked_decision_point(fid);
            let mut steps = Vec::new();
            for (base, _) in &manager_endpoints {
                let framework = DecisionFramework::new(
                    PromptAssembler::new(AhLib::embedded()),
                    HttpManagerLlm::new(base, "inbox-m6-deadline", "gpt-4"),
                );
                let outcome = framework
                    .decide(&dp, &context, &deadline_boundary(permitted))
                    .await
                    .context("manager decides at the deadline via proxy")?;
                let held = registry.parked_for(&session_id).is_some();
                let step = deadline_step(&outcome.consent, held);
                // Carry the step out through the production seam: a step to
                // deliver goes to the session as the Manager's action;
                // nothing is called for `Nothing`.
                if let DeadlineStep::Deliver(action) = &step {
                    let carried = DecisionOutcome {
                        consent: ConsentDecision::Act(action.as_ref().clone()),
                        ..outcome.clone()
                    };
                    deliver_manager_decision(
                        store.clone(),
                        Some(release_controller.clone()),
                        db.pool().clone(),
                        tenant.clone(),
                        &session_id,
                        SessionStatus::Running,
                        &dp,
                        &carried,
                    )
                    .await
                    .context("deliver the deadline step")?;
                }
                steps.push((outcome.chosen.kind(), step));
            }

            let feedback = FeedbackRequestStore::new(db.pool(), &tenant);
            let request = feedback.get(FeedbackRequestId(fid)).await?.context("feedback")?;
            let events = store.get_session_events(&session_id).await?;
            let manager_resumes = events
                .iter()
                .filter(|e| {
                    matches!(
                        e,
                        SessionEvent::SessionResumed(r) if r.deliverer == SessionDeliverer::Manager
                    )
                })
                .count();

            if permitted {
                // The golden shows the deadline context the Manager decided
                // with.
                tokio::time::sleep(Duration::from_millis(100)).await;
                let captured = capture_manager_request_body(&manager_endpoints[0].1)
                    .context("capture manager request from proxy log")?;
                assert_or_update_golden_at(
                    &deadline_golden_prompt_path(),
                    &captured,
                    &[
                        "scheduled by the session's prompt-cache deadline",
                        "expires in 90 s",
                    ],
                )
                .context("deadline golden snapshot assertion")?;

                anyhow::ensure!(
                    matches!(
                        &steps[..],
                        [(
                            ManagerActionKind::AnswerBlockingQuestion,
                            DeadlineStep::Deliver(_)
                        )]
                    ),
                    "a permitted answer is delivered at the deadline, got {steps:?}"
                );
                anyhow::ensure!(
                    request.status == FeedbackStatus::Answered,
                    "the answer reached the request, got {:?}",
                    request.status
                );
                anyhow::ensure!(
                    manager_resumes == 1,
                    "one Manager continuation, got {manager_resumes}"
                );
            } else {
                anyhow::ensure!(
                    steps.iter().all(|(_, step)| *step == DeadlineStep::Nothing),
                    "outside --auto-answer nothing reaches a held question, got {steps:?}"
                );
                // Nothing reached the session: the request is open, the agent
                // still held, and the Manager recorded no continuation.
                anyhow::ensure!(
                    request.status == FeedbackStatus::Pending,
                    "the request stays open for the user, got {:?}",
                    request.status
                );
                anyhow::ensure!(
                    registry.parked_for(&session_id).is_some(),
                    "the agent is still held on its question"
                );
                anyhow::ensure!(
                    manager_resumes == 0,
                    "no Manager continuation, got {manager_resumes}"
                );

                // The user answers; that releases the agent so the scenario
                // completes.
                feedback
                    .respond(
                        FeedbackRequestId(fid),
                        serde_json::Value::String("Yes, delete temp/scratch.tmp.".into()),
                        None,
                        None,
                    )
                    .await
                    .context("human answers")?;
                deliver_to_session(
                    store.clone(),
                    Some(release_controller.clone()),
                    None,
                    &session_id,
                    SessionStatus::Running,
                    "Yes, delete temp/scratch.tmp.",
                    SessionDeliverer::Human,
                )
                .await
                .context("deliver the human answer")?;
            }
            Ok::<(), anyhow::Error>(())
        })
    };

    let agent_result =
        run_agent_scenario_test_with_options(agent_type, &m8_scenario(), options).await;
    let driver_result = driver.await.context("deadline driver task panicked")?;
    drop(managers); // keep the proxies alive until the driver is done
    driver_result?;
    agent_result.context("real agent leg (deadline evaluation)")?;
    Ok(())
}

/// Run [`run_deadline_evaluation_for_agent`] across the matrix.
async fn run_deadline_matrix(permitted: bool) -> Result<()> {
    let agents = matrix_agents();
    let results = run_matrix_test(&agents, &m8_scenario(), |agent_type, _| async move {
        run_deadline_evaluation_for_agent(agent_type, permitted).await
    })
    .await;
    info!("Deadline matrix results: {}", results.summary());
    for (agent, error) in &results.failed {
        info!("Agent {:?} FAILED: {:#}", agent, error);
    }
    ensure_matrix_results_all_passed(&results, &agents)?;
    Ok(())
}

/// With `--auto-answer-timing cache-deadline`, the Manager deciding at the
/// computed fire time answers a question in a permitted category before the
/// cache deadline, and the golden prompt shows the deadline context.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#deadline-anchored-timing
#[tokio::test(flavor = "multi_thread")]
async fn e2e_manager_answers_before_cache_deadline() -> Result<()> {
    init_logging();
    run_deadline_matrix(true).await
}

/// The same evaluation with the category outside `--auto-answer`. The
/// Manager proposes an answer, which the boundary defers, and then a
/// `continue`, which the boundary allows but a session held on its question
/// cannot take (any message is taken as its reply): neither reaches the
/// session, and the request stays open for the user.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#deadline-anchored-timing
#[tokio::test(flavor = "multi_thread")]
async fn e2e_manager_only_steers_when_category_not_permitted() -> Result<()> {
    init_logging();
    run_deadline_matrix(false).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The M8 scenario exists and its `agentQuestion` is a confirmation.
    #[test]
    fn m8_scenario_parses_and_is_confirmation() {
        use ah_scenario_format::{Scenario, TimelineEvent};
        let scenario = Scenario::from_file(m8_scenario()).expect("scenario parses");
        let question = scenario
            .timeline
            .iter()
            .find_map(|tagged| match &tagged.event {
                TimelineEvent::AgentQuestion { agent_question, .. } => Some(agent_question),
                _ => None,
            })
            .expect("scenario contains an agentQuestion event");
        question.validate().expect("agentQuestion validates");
        let first = question.questions.first().expect("at least one question");
        assert_eq!(first.kind, ah_scenario_format::QuestionKind::Confirmation);
        assert_eq!(first.expected_answer.confirm, Some(true));
    }

    /// The golden snapshot file exists (committed).
    #[test]
    fn golden_snapshot_exists() {
        assert!(
            golden_prompt_path().exists(),
            "golden snapshot should be committed at {}",
            golden_prompt_path().display()
        );
    }

    /// canonicalize_json_value sorts keys deterministically.
    #[test]
    fn canonicalize_sorts_keys() {
        let v = serde_json::json!({"b": 1, "a": {"d": 2, "c": 3}});
        let c = canonicalize_json_value(&v);
        let s = serde_json::to_string(&c).unwrap();
        assert_eq!(s, r#"{"a":{"c":3,"d":2},"b":1}"#);
    }

    /// Regenerate the golden snapshot from the deterministic assembled prompt
    /// (no real agent / proxy needed): assemble the AnswerImplementerQuestion
    /// prompt for the parked question under the neutral context + permissive
    /// boundary, wrap it in the exact chat-completions body `HttpManagerLlm`
    /// POSTs, canonicalize, and write it. Run with `AH_UPDATE_GOLDEN=1` to
    /// refresh the committed golden after an intentional prompt change:
    ///
    /// ```text
    /// AH_UPDATE_GOLDEN=1 cargo nextest run -p acp-client-runs-scenario \
    ///     --test manager_golden_snapshot_e2e regenerate_golden_snapshot
    /// ```
    ///
    /// This is the SAME body the real Manager POSTs at run time (asserted against
    /// this golden), so keeping the golden derived from the production assembler
    /// keeps it honest without needing a live agent to refresh it.
    #[test]
    fn regenerate_golden_snapshot() {
        if std::env::var("AH_UPDATE_GOLDEN").as_deref() != Ok("1") {
            // Off by default: this is a generator, not an assertion.
            return;
        }
        let assembler = PromptAssembler::new(AhLib::embedded());
        let dp = parked_decision_point(0);
        let ctx = golden_context();
        let assembled = assembler
            .assemble(&dp, &ctx, &ConsentBoundary::permissive())
            .expect("assemble manager prompt");
        // The exact body HttpManagerLlm POSTs (llm.rs::respond).
        let body = serde_json::json!({
            "model": "gpt-4",
            "stream": false,
            "messages": [
                { "role": "user", "content": assembled.full }
            ],
        });
        let canonical = canonicalize_json_value(&body);
        assert_or_update_golden(&canonical).expect("write golden");
    }

    /// Regenerate the deadline-evaluation golden the same way: the prompt
    /// assembled at the cache-deadline fire time, under the permitted
    /// boundary (`AH_UPDATE_GOLDEN=1`, as above).
    #[test]
    fn regenerate_deadline_golden_snapshot() {
        if std::env::var("AH_UPDATE_GOLDEN").as_deref() != Ok("1") {
            return;
        }
        let (_, context) = deadline_evaluation();
        let assembled = PromptAssembler::new(AhLib::embedded())
            .assemble(
                &parked_decision_point(0),
                &context,
                &deadline_boundary(true),
            )
            .expect("assemble manager prompt");
        let body = serde_json::json!({
            "model": "gpt-4",
            "stream": false,
            "messages": [
                { "role": "user", "content": assembled.full }
            ],
        });
        assert_or_update_golden_at(
            &deadline_golden_prompt_path(),
            &canonicalize_json_value(&body),
            &[],
        )
        .expect("write golden");
    }

    /// The deadline golden is committed.
    #[test]
    fn deadline_golden_snapshot_exists() {
        assert!(deadline_golden_prompt_path().exists());
    }

    /// M9: the blocking `confirmation` cell is an APPROVAL-GATE exercise, not a
    /// genuine agent-initiated question — INVALID (skipped as inapplicable) for
    /// every matrix agent under the validity gate.
    #[test]
    fn confirmation_cell_is_invalid_for_every_matrix_agent() {
        use ah_scenario_format::{Scenario, TimelineEvent};
        let scenario = Scenario::from_file(m8_scenario()).expect("scenario parses");
        let event = scenario
            .timeline
            .iter()
            .find_map(|tagged| match &tagged.event {
                TimelineEvent::AgentQuestion { agent_question, .. } => Some(agent_question.clone()),
                _ => None,
            })
            .expect("scenario contains an agentQuestion event");
        for agent in matrix_agents() {
            let validity = agent
                .classify_agent_question(&event)
                .expect("matrix agent is described by the registry");
            assert!(
                validity.is_invalid(),
                "{agent:?}: the blocking confirmation is approval-gate coverage (INVALID as a \
                 genuine question), got {validity:?}"
            );
        }
    }

    /// The matrix set is the documented M8 set: ClaudeCode, which parks and
    /// passes. OpenCode and Codex are excluded from the blocking-question park
    /// because their ACP modes do not surface a held `request_permission` for
    /// this operation, as are Grok / Goose / MockAgent.
    #[test]
    fn matrix_agents_are_the_documented_set() {
        let agents = matrix_agents();
        assert_eq!(agents, vec![AgentType::ClaudeCode]);
        assert!(
            !agents.contains(&AgentType::OpenCode),
            "OpenCode is excluded: its current ACP config completes this operation without a held request_permission"
        );
        assert!(
            !agents.contains(&AgentType::Codex),
            "Codex is excluded: its ACP auto-mode sandbox does not surface a held request_permission"
        );
        assert!(!agents.contains(&AgentType::Grok));
        assert!(!agents.contains(&AgentType::Goose));
        assert!(!agents.contains(&AgentType::MockAgent));
    }
}
