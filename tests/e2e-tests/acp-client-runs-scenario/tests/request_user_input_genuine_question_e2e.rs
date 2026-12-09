// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Question-Automation **M10** — Genuine agent-initiated question E2E
//! (Codex `request_user_input`, Plan mode).
//!
//! The genuine-question analogue of M8's held-`request_permission` pipe. Where
//! M8 drove an ACP `session/request_permission` APPROVAL GATE (a client-mediated
//! tool-approval, NOT an agent-initiated question), M10 drives a GENUINE
//! agent-initiated question: Codex's own `request_user_input` tool, which
//! presents a `single_choice` of 2–3 options (the client auto-adds a free-form
//! "Other") and is "only available in Plan mode".
//!
//! # What genuinely runs here
//!
//! 1. **Proxy scripting of a genuine `request_user_input` call.** The mock LLM
//!    proxy shapes the scenario `agentQuestion` (Codex) into a real
//!    `request_user_input` function-call — the way it already emits other Codex
//!    tool calls — matching the captured schema shape (see
//!    `llm-api-proxy::scenario::question_tool_use_for`). Asserted by
//!    [`m10_scenario_scripts_request_user_input`].
//!
//! 2. **ACP-client recognition → park → release → tool-result.** The production
//!    [`RestAcpClient::park_request_user_input`] RECOGNIZES an inbound
//!    `request_user_input` tool call (which arrives as an ACP tool call, NOT as
//!    `request_permission`), routes it into the EXISTING M4 park seam (parks the
//!    session + emits `SessionAwaitingInput` + `SessionEvent::AgentQuestion`
//!    kind=single_choice, HOLDS), and on an answer delivered through
//!    `Session::deliver` → `answer_question` maps the selected option back to the
//!    tool RESULT the agent expects (`RequestUserInputResponse`, keyed by
//!    question id). Exercised end-to-end (with a scripted inbound call) by both
//!    named verification tests below.
//!
//! Both the human path (mode a) and the Manager path (mode b, with the M8-style
//! assembled-prompt golden snapshot) drive the SAME production release bridge.
//!
//! # The real-agent blocker (documented, not faked)
//!
//! The milestone's final deliverable — driving a REAL Codex in Plan mode to a
//! GENUINE `request_user_input` question that parks and is unblocked over ACP —
//! is BLOCKED by the ACP adapter, and per the M10 rules this is documented, not
//! substituted with a `request_permission` gate:
//!
//! - Codex's `request_user_input` tool (codex-core
//!   `tools/handlers/request_user_input.rs`) emits an `EventMsg::RequestUserInput`
//!   and awaits an `Op::UserInputAnswer { id, response }` submitted back.
//! - The `codex-acp` ACP adapter (both the installed 0.12.0 and the vendored
//!   0.16.0) treats `EventMsg::RequestUserInput(..)` as an **"Unexpected event"**
//!   (`thread.rs`, warn-logged only): it NEVER surfaces the question to the ACP
//!   client as a tool call / permission request, and NEVER submits the answering
//!   `Op::UserInputAnswer` back to codex-core.
//!
//! So over ACP a real Codex `request_user_input` call has no client-visible
//! surface to recognize and no answer channel to release it: the tool would hang
//! and codex-core would eventually report "cancelled before receiving a
//! response". Plan mode itself is reachable (codex-acp exposes approval-preset
//! session modes), but the tool's answer transport is not plumbed through the
//! adapter. The genuine real-Codex leg therefore cannot run in this harness
//! until `codex-acp` routes `RequestUserInput` to the client and submits
//! `Op::UserInputAnswer`. It is recorded here as a tracked skip, NOT faked.
//!
//! @tag manager
//! @tag manager-decision
//! @tag agent-question
//! @spec milestones/Agent-Question-Automation.milestones.org

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use acp_client_runs_scenario::proxy_handle::ProxyHandle;
use acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary;
use anyhow::{Context, Result};
use tracing::info;

use ah_lib_loader::AhLib;
use ah_local_db::{
    CreateFeedbackRequestParams, CreateTaskParams, Database, FeedbackRequestId,
    FeedbackRequestStore, FeedbackStatus, FeedbackType, PoolConfig, TaskId, TaskStore,
    TenantContext,
};
use ah_manager_agent::decision::{
    ConsentBoundary, DecisionContext, DecisionFramework, DecisionPoint, HttpManagerLlm,
    ManagerActionKind, PromptAssembler,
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

fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

// ---------------------------------------------------------------------------
// Scenario / golden paths.
// ---------------------------------------------------------------------------

fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests")
        .join("scenarios")
}

/// The M10 genuine-question scenario (a genuine single_choice `request_user_input`).
fn m10_scenario() -> PathBuf {
    scenarios_dir().join("e2e").join("agent_question_request_user_input.yaml")
}

fn manager_scenario_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("scenarios")
        .join("manager")
        .join(name)
}

fn golden_prompt_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join("manager_golden")
        .join("manager_answer_request_user_input_prompt.json")
}

/// The parked genuine question, embedded (with the M10 marker) in the assembled
/// AnswerImplementerQuestion prompt so the Manager proxy scenario matches it.
const PARKED_QUESTION: &str =
    "Which authentication method should I implement? AQA-M10-MARKER-PARKED";

/// The genuine option the Manager selects (and the human answers with) — the
/// label the release bridge maps back to the `request_user_input` tool result.
const SELECTED_OPTION_LABEL: &str = "JWT (Recommended)";

/// The stable question id (matches the scenario `agentQuestion` id), used to key
/// the answer in the `RequestUserInputResponse` tool result.
const QUESTION_ID: &str = "auth_method";

// ---------------------------------------------------------------------------
// DB / session seeding (mirrors the M8 golden E2E).
// ---------------------------------------------------------------------------

fn make_request() -> CreateTaskRequest {
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "add authentication to the API".into(),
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
                software: AgentSoftware::Codex,
                version: "latest".into(),
            },
            model: "gpt-5-codex".into(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("codex".into()),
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

async fn seed_session_and_feedback(
    db: &Database,
    store: &DatabaseSessionStore,
    session_id: &str,
) -> i64 {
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
    TaskStore::new(db.pool(), &tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId(session_id.to_string())),
            prompt: "add authentication to the API".into(),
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
// The production park client + a scripted inbound request_user_input.
// ---------------------------------------------------------------------------

/// Build the production ACP park client (non-auto-approve, park seam attached)
/// and its parked-question registry — the SAME seam M8 uses.
async fn build_park_client() -> (Arc<RestAcpClient>, ParkedQuestionRegistry) {
    let acp_client = RestAcpClient::with_config(RestAcpClientConfig {
        auto_approve_permissions: false,
        ..Default::default()
    });
    let registry = ParkedQuestionRegistry::new();
    acp_client.set_question_park(Arc::new(registry.clone())).await;
    (acp_client, registry)
}

/// The raw `request_user_input` tool-input a real Codex would emit for the M10
/// scenario, matching the captured schema shape. In a genuine run this arrives
/// from the real agent over ACP; here it stands in for the (blocked) real-agent
/// surface so the recognition → park → release → tool-result pipe is exercised
/// end-to-end through the PRODUCTION client.
fn scripted_request_user_input() -> serde_json::Value {
    serde_json::json!({
        "questions": [{
            "id": QUESTION_ID,
            "header": "Auth",
            "question": "Which authentication method should I implement?",
            "options": [
                { "label": "JWT (Recommended)", "description": "Stateless bearer tokens" },
                { "label": "Sessions", "description": "Server-side session store" }
            ]
        }]
    })
}

// ---------------------------------------------------------------------------
// Manager proxy + golden snapshot (reuse of the M8 mechanism).
// ---------------------------------------------------------------------------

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
        let assembled = body
            .get("messages")
            .and_then(|m| m.as_array())
            .and_then(|arr| {
                arr.iter().find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
            })
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .unwrap_or_default();
        if assembled.contains("AQA-M10-MARKER-PARKED") {
            matched = Some(body.clone());
        }
    }

    let body = matched.context(
        "no manager request embedding AQA-M10-MARKER-PARKED found in the proxy request log",
    )?;
    Ok(canonicalize_json_value(&body))
}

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

fn assert_or_update_golden(captured: &serde_json::Value) -> Result<()> {
    let golden_path = golden_prompt_path();
    let captured_pretty = serde_json::to_string_pretty(captured)? + "\n";

    if std::env::var("AH_UPDATE_GOLDEN").as_deref() == Ok("1") {
        if let Some(parent) = golden_path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(&golden_path, &captured_pretty)
            .with_context(|| format!("write golden {}", golden_path.display()))?;
        info!("Updated golden snapshot: {}", golden_path.display());
        return Ok(());
    }

    let golden = std::fs::read_to_string(&golden_path).with_context(|| {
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
    let assembled = captured
        .get("messages")
        .and_then(|m| m.as_array())
        .and_then(|arr| arr.first())
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or_default();
    for needle in [
        "AQA-M10-MARKER-PARKED",
        "Consent/safety boundary:",
        "Effective autonomy bias for this request: 0.50",
        "/repo/specs",
        "Which authentication method should I implement?",
    ] {
        anyhow::ensure!(
            assembled.contains(needle),
            "golden assembled prompt is missing expected content {needle:?}"
        );
    }
    Ok(())
}

fn parked_decision_point(fid: i64) -> DecisionPoint {
    DecisionPoint::parked(fid.to_string(), PARKED_QUESTION, vec![])
}

fn golden_context() -> DecisionContext {
    DecisionContext::neutral("/repo/specs")
}

// ---------------------------------------------------------------------------
// Mode (b): auto-answer ON — the real Manager answers; golden asserted; the
// selected option is released and mapped to the request_user_input tool result.
// ---------------------------------------------------------------------------

async fn run_mode_b() -> Result<()> {
    let log_dir = tempfile::tempdir().context("golden log tempdir")?;
    let request_log = log_dir.path().join("manager-requests.ndjson");
    let manager_proxy =
        spawn_manager_proxy_with_log("manager-answer-request-user-input-m10.yaml", &request_log)
            .await;
    let manager_base = format!("{}/v1", manager_proxy.base_url());

    let (_db_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let (acp_client, registry) = build_park_client().await;

    let release_controller: Arc<dyn TaskController> = Arc::new(
        BlockingQuestionReleaseController::new(acp_client.clone(), registry.clone()),
    );

    let session_id = "aqa-m10-mode-b-session";

    // The genuine request_user_input parks + holds on the PRODUCTION client (in a
    // LocalSet, as the ACP client trait is `?Send`). This stands in for the
    // real-agent ACP surface, which codex-acp does not expose (documented
    // blocker); everything else is the production pipe.
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let park_client = acp_client.clone();
            let raw_input = scripted_request_user_input();
            let sid = session_id.to_string();
            let park_task = tokio::task::spawn_local(async move {
                park_client.park_request_user_input(&sid, "codex-ruinput-1", &raw_input).await
            });

            // Wait for the park (the seam records it in the registry).
            let parked = registry
                .wait_for_park_any(Duration::from_secs(10))
                .await
                .context("genuine request_user_input parked")?;
            anyhow::ensure!(
                parked.session_id == session_id,
                "parked under the expected session id"
            );
            // The genuine question was recognized + parked as a single_choice (NOT
            // a request_permission approval gate) — the M10 recognition contract.
            anyhow::ensure!(
                parked.question.kind
                    == ah_rest_api_contract::SessionAgentQuestionKind::SingleChoice,
                "the park recognized a genuine single_choice question, got {:?}",
                parked.question.kind
            );

            // Seed the DB session + feedback request under the parked session id.
            let fid = seed_session_and_feedback(&db, &store, session_id).await;
            set_status(&store, session_id, SessionStatus::Running).await;

            // The real Manager decides via the production HttpManagerLlm → proxy.
            let assembler = PromptAssembler::new(AhLib::embedded());
            let ctx = golden_context();
            let dp = parked_decision_point(fid);
            let llm = HttpManagerLlm::new(&manager_base, "aqa-m10-answer", "gpt-4");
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
            tokio::time::sleep(Duration::from_millis(100)).await;
            let captured = capture_manager_request_body(&request_log)
                .context("capture manager request from proxy log")?;
            assert_or_update_golden(&captured).context("golden snapshot assertion")?;

            // Carry the decision out through the production Session::deliver seam;
            // the release controller resolves the held request_user_input and the
            // park maps the selected option to the tool result.
            let delivered = deliver_manager_decision(
                store.clone(),
                Some(release_controller.clone()),
                db.pool().clone(),
                TenantContext::default(),
                session_id,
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

            // The park returns the tool RESULT the agent expects, keyed by id.
            let tool_result = park_task
                .await
                .context("park task join")?
                .context("park_request_user_input returned a tool result")?;
            anyhow::ensure!(
                tool_result
                    == serde_json::json!({
                        "answers": { QUESTION_ID: { "answers": [SELECTED_OPTION_LABEL] } }
                    }),
                "the delivered answer maps to the request_user_input tool result, got {tool_result}"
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

            // Exactly one Manager-driven prevented halt.
            let events = store.get_session_events(session_id).await.unwrap();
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
                session_id,
                ah_analytics::prevented_halts::leaf::MANAGER_CONTINUE,
            );
            anyhow::ensure!(
                manager_count == 1,
                "prevented-halts processor counts exactly one manager.continue, got {manager_count}"
            );

            Ok::<(), anyhow::Error>(())
        })
        .await?;

    drop(manager_proxy);
    Ok(())
}

// ---------------------------------------------------------------------------
// Mode (a): auto-answer OFF — the human answer path releases the question; the
// Manager is NOT consulted.
// ---------------------------------------------------------------------------

async fn run_mode_a() -> Result<()> {
    let (_db_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let (acp_client, registry) = build_park_client().await;

    let release_controller: Arc<dyn TaskController> = Arc::new(
        BlockingQuestionReleaseController::new(acp_client.clone(), registry.clone()),
    );

    let session_id = "aqa-m10-mode-a-session";

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let park_client = acp_client.clone();
            let raw_input = scripted_request_user_input();
            let sid = session_id.to_string();
            let park_task = tokio::task::spawn_local(async move {
                park_client.park_request_user_input(&sid, "codex-ruinput-1", &raw_input).await
            });

            let _parked = registry
                .wait_for_park_any(Duration::from_secs(10))
                .await
                .context("genuine request_user_input parked")?;

            let fid = seed_session_and_feedback(&db, &store, session_id).await;
            set_status(&store, session_id, SessionStatus::Running).await;

            // The human answer path (inline-card submit → respond → Session::deliver
            // with deliverer = Human), routed through the release controller.
            let tenant = TenantContext::default();
            FeedbackRequestStore::new(db.pool(), &tenant)
                .respond(
                    FeedbackRequestId(fid),
                    serde_json::Value::String(SELECTED_OPTION_LABEL.into()),
                    None,
                    None,
                )
                .await
                .context("human marks the feedback request answered")?;

            let _outcome = deliver_to_session(
                store.clone(),
                Some(release_controller.clone()),
                None,
                session_id,
                SessionStatus::Running,
                SELECTED_OPTION_LABEL,
                SessionDeliverer::Human,
            )
            .await
            .context("deliver human answer (release parked question)")?;

            // The park maps the human answer to the tool result.
            let tool_result = park_task
                .await
                .context("park task join")?
                .context("park_request_user_input returned a tool result")?;
            anyhow::ensure!(
                tool_result
                    == serde_json::json!({
                        "answers": { QUESTION_ID: { "answers": [SELECTED_OPTION_LABEL] } }
                    }),
                "the human answer maps to the request_user_input tool result, got {tool_result}"
            );

            // The Manager was NOT consulted.
            let events = store.get_session_events(session_id).await.unwrap();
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
        .await?;

    Ok(())
}

// ---------------------------------------------------------------------------
// The documented real-Codex blocker: record a tracked skip for the real-agent
// leg (codex-acp does not surface RequestUserInput / submit Op::UserInputAnswer).
// ---------------------------------------------------------------------------

fn record_real_codex_blocker_skip(test_name: &str) {
    let reason = "codex-acp (installed 0.12.0 / vendored 0.16.0) treats EventMsg::RequestUserInput \
                  as an Unexpected event: it does not surface the genuine request_user_input \
                  question to the ACP client nor submit Op::UserInputAnswer, so a real Codex \
                  request_user_input call has no client-visible ACP surface to recognize and no \
                  answer channel to release. The genuine real-agent leg is blocked at the ACP \
                  adapter; the proxy scripting + ACP recognition/park/release/tool-result pipe is \
                  exercised end-to-end via the production RestAcpClient with a scripted inbound \
                  call instead. NOT substituted with a request_permission gate.";
    ci_skip_tracker::record_skipped_test(test_name, reason);
    info!("TRACKED SKIP (real Codex request_user_input leg): {reason}");
}

// ---------------------------------------------------------------------------
// Named verification tests (fixed names per the M10 milestone).
// ---------------------------------------------------------------------------

/// M10 verification: a genuine single_choice `request_user_input` question is
/// recognized as an inbound ACP tool call, parked through the existing seam, and
/// the delivered answer (HUMAN path) unblocks it — mapped back to the
/// `RequestUserInputResponse` tool result the agent expects.
///
/// The proxy scripting + production `RestAcpClient` recognition/park/release
/// pipe runs for real. The REAL-Codex-over-ACP leg is a documented tracked skip
/// (codex-acp does not plumb the `request_user_input` answer transport — see the
/// module docs and the M10 milestone `notes:`).
#[tokio::test(flavor = "multi_thread")]
async fn e2e_codex_request_user_input_genuine_question_unblocks() -> Result<()> {
    init_logging();
    info!("Test: e2e_codex_request_user_input_genuine_question_unblocks");
    run_mode_a().await.context("human path (mode a)")?;
    record_real_codex_blocker_skip("e2e_codex_request_user_input_genuine_question_unblocks");
    Ok(())
}

/// M10 verification: with auto-answer ON, the real Manager's assembled prompt for
/// the genuine `request_user_input` question matches the golden snapshot; the
/// scripted Manager answer is delivered via `Session::deliver`, released through
/// the bridge, and mapped back to the `RequestUserInputResponse` tool result;
/// exactly one prevented halt in the `manager.continue` leaf is counted.
///
/// The REAL-Codex-over-ACP leg is a documented tracked skip (as above).
#[tokio::test(flavor = "multi_thread")]
async fn e2e_codex_request_user_input_manager_golden_snapshot() -> Result<()> {
    init_logging();
    info!("Test: e2e_codex_request_user_input_manager_golden_snapshot");
    run_mode_b().await.context("manager golden path (mode b)")?;
    record_real_codex_blocker_skip("e2e_codex_request_user_input_manager_golden_snapshot");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The M10 scenario parses and its `agentQuestion` is a genuine single_choice
    /// (NOT a confirmation / approval gate).
    #[test]
    fn m10_scenario_parses_and_is_single_choice() {
        use ah_scenario_format::{Scenario, TimelineEvent};
        let scenario = Scenario::from_file(m10_scenario()).expect("scenario parses");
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
        assert_eq!(first.kind, ah_scenario_format::QuestionKind::SingleChoice);
        assert_eq!(first.id.as_deref(), Some(QUESTION_ID));
    }

    /// The M10 `agentQuestion` is a GENUINE, supported question for Codex in Plan
    /// mode over the NATIVE transport (single_choice request_user_input) — NOT
    /// invalid, NOT an approval gate. (Outside Plan mode it is invalid, matching
    /// the tool's constraint.) The ACP-transport case is covered by the M11 test
    /// [`test_transport_unsupported_for_codex_request_user_input_over_acp`].
    #[test]
    fn m10_question_is_genuine_for_codex_in_plan_mode() {
        use ah_scenario_format::agent_question::{
            AgentMode, QuestionAgent, QuestionMechanism, QuestionTransport, QuestionValidity,
            classify,
        };
        use ah_scenario_format::{Scenario, TimelineEvent};
        let scenario = Scenario::from_file(m10_scenario()).expect("scenario parses");
        let event = scenario
            .timeline
            .iter()
            .find_map(|tagged| match &tagged.event {
                TimelineEvent::AgentQuestion { agent_question, .. } => Some(agent_question.clone()),
                _ => None,
            })
            .expect("scenario contains an agentQuestion event");

        // Plan mode, native transport: genuinely supported via request_user_input.
        let plan = classify(
            &event,
            QuestionAgent::Codex,
            Some("v0.11.1-acp"),
            AgentMode::Plan,
            QuestionTransport::Native,
        );
        assert!(
            matches!(
                plan,
                QuestionValidity::Supported {
                    mechanism: QuestionMechanism::QuestionTool {
                        tool_name: "request_user_input"
                    }
                }
            ),
            "genuine single_choice request_user_input is supported in Plan mode natively, got {plan:?}"
        );

        // Default mode: the tool is Plan-mode-only, so it is invalid there — the
        // real reason the real-agent leg must drive Plan mode.
        let default = classify(
            &event,
            QuestionAgent::Codex,
            Some("v0.11.1-acp"),
            AgentMode::Default,
            QuestionTransport::Native,
        );
        assert!(
            default.is_invalid(),
            "outside Plan mode the tool is invalid"
        );
    }

    /// **M11**: the Codex `request_user_input` tool exists in codex-core (and is
    /// declared in the ACP tool-definition fixtures) but the codex-acp adapter
    /// (<= 0.16.0) does NOT surface the `RequestUserInput` event to the ACP
    /// client nor plumb the answer back (upstream PR #206 closed-unmerged). This
    /// M10 blocker is now a first-class MODEL fact: `classify(...)` over the ACP
    /// transport returns `Invalid { TransportUnsupported { Codex, Acp } }`, while
    /// over the NATIVE transport (in Plan mode) the same question is `Supported`.
    ///
    /// This is what lets AH "adapt behavior accordingly": it will NOT attempt a
    /// question an agent cannot surface over the transport AH drives it through.
    #[test]
    fn test_transport_unsupported_for_codex_request_user_input_over_acp() {
        use ah_scenario_format::agent_question::{
            AgentMode, InvalidReason, QuestionAgent, QuestionMechanism, QuestionTransport,
            QuestionValidity, classify,
        };
        use ah_scenario_format::{Scenario, TimelineEvent};
        let scenario = Scenario::from_file(m10_scenario()).expect("scenario parses");
        let event = scenario
            .timeline
            .iter()
            .find_map(|tagged| match &tagged.event {
                TimelineEvent::AgentQuestion { agent_question, .. } => Some(agent_question.clone()),
                _ => None,
            })
            .expect("scenario contains an agentQuestion event");

        // Over the ACP transport (how AH drives Codex): INVALID —
        // TransportUnsupported { Codex, Acp }. The tool IS declared, but codex-acp
        // <= 0.16.0 drops the event, so the round-trip is unreachable over ACP.
        let over_acp = classify(
            &event,
            QuestionAgent::Codex,
            Some("v0.11.1-acp"),
            AgentMode::Plan,
            QuestionTransport::Acp,
        );
        assert!(
            matches!(
                over_acp.invalid_reason(),
                Some(InvalidReason::TransportUnsupported {
                    agent: QuestionAgent::Codex,
                    transport: QuestionTransport::Acp,
                    ..
                })
            ),
            "Codex request_user_input over ACP must be TransportUnsupported (codex-acp <= 0.16.0 drops the event), got {over_acp:?}"
        );

        // Over the NATIVE transport in Plan mode: the tool genuinely works —
        // Supported via request_user_input.
        let over_native = classify(
            &event,
            QuestionAgent::Codex,
            Some("v0.11.1-acp"),
            AgentMode::Plan,
            QuestionTransport::Native,
        );
        assert!(
            matches!(
                over_native,
                QuestionValidity::Supported {
                    mechanism: QuestionMechanism::QuestionTool {
                        tool_name: "request_user_input"
                    }
                }
            ),
            "Codex request_user_input genuinely works over the native transport in Plan mode, got {over_native:?}"
        );
    }

    /// The scripted inbound tool-input is recognized as a genuine
    /// `request_user_input` by the production parser (and a non-question is not).
    #[test]
    fn scripted_input_is_recognized_as_request_user_input() {
        use ah_rest_server::parse_request_user_input;
        let parsed = parse_request_user_input(&scripted_request_user_input())
            .expect("recognized as request_user_input");
        assert_eq!(parsed.questions.len(), 1);
        assert_eq!(parsed.questions[0].id, QUESTION_ID);
        assert_eq!(parsed.questions[0].options.len(), 2);
        assert!(parse_request_user_input(&serde_json::json!({ "cmd": "ls" })).is_none());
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

    /// Regenerate the golden snapshot from the deterministic assembled prompt.
    /// Run with `AH_UPDATE_GOLDEN=1` to refresh after an intentional change:
    ///
    /// ```text
    /// AH_UPDATE_GOLDEN=1 cargo nextest run -p acp-client-runs-scenario \
    ///     --test request_user_input_genuine_question_e2e regenerate_golden_snapshot
    /// ```
    #[test]
    fn regenerate_golden_snapshot() {
        if std::env::var("AH_UPDATE_GOLDEN").as_deref() != Ok("1") {
            return;
        }
        let assembler = PromptAssembler::new(AhLib::embedded());
        let dp = parked_decision_point(0);
        let ctx = golden_context();
        let assembled = assembler
            .assemble(&dp, &ctx, &ConsentBoundary::permissive())
            .expect("assemble manager prompt");
        let body = serde_json::json!({
            "model": "gpt-4",
            "stream": false,
            "messages": [ { "role": "user", "content": assembled.full } ],
        });
        let canonical = canonicalize_json_value(&body);
        assert_or_update_golden(&canonical).expect("write golden");
    }
}
