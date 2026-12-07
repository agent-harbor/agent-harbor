// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Question-Automation **M3/M9** — Multi-Session Manager-Reply
//! integration (approval-gate + manager-delivery coverage).
//!
//! CANDID CORRECTION (M9): this capstone was written under the M2/M3
//! *substitution* model and drove an ACP `session/request_permission` approval
//! GATE as if it were an agent-initiated `confirmation` question. Under the M9
//! no-substitution model `request_permission` is a client-mediated tool-approval
//! (the `permissions` category), never a question — and the `confirmation`
//! `agentQuestion` is INVALID (skipped as inapplicable) for every ACP agent here
//! (see `agent_question_matrix_confirm.rs::test_corrected_matrix_skips_invalid_cells`).
//! The valuable coverage is KEPT and correctly relabeled: the real-agent leg is
//! **tool-approval** coverage (the agent parks on a `request_permission` gate and
//! is released), and the Manager leg + prevented-halts derivation is genuine
//! **Manager-delivery** coverage (agent-agnostic). The genuine agent-initiated
//! question E2E is **M10**.
//!
//! It combines, in one test, the two legs against **real agent software**,
//! mocking only the LLM (both the implementation agent's LLM and the Manager's
//! LLM are scripted through the LLM API Proxy — the agent BINARY is real):
//!
//! ```text
//!   REAL implementation agent (Codex / ClaudeCode)
//!        │  raises a request_permission APPROVAL GATE (answeredBy: manager) and parks
//!        │  (a tool-approval, NOT a genuine agent-initiated question)
//!        ▼
//!   REAL Manager
//!        │  real DecisionFramework (M0) assembles the AnswerImplementerQuestion
//!        │  prompt → production HttpManagerLlm POSTs it to the LLM API Proxy
//!        │  (scripted answer) → typed ManagerAction(answer_blocking_question)
//!        ▼
//!   ManagerDelivery::carry_out → Session::deliver(deliverer = Manager)   (MDM M1)
//!        │  - marks the originating feedback request Answered
//!        ├─ LIVE session   → pushed to the running backend (agent consumes now)
//!        └─ DORMANT session→ resumed; the resumed agent consumes the answer
//!        ▼  emits SessionResumed{deliverer = Manager} either way
//!   Prevented-Halts derivation (SA M1) over the recorded events → EXACTLY ONE.
//! ```
//!
//! # What each leg proves and why they compose
//!
//! - The **real-agent leg** (`run_agent_scenario_test` over
//!   `tests/scenarios/e2e/agent_question_manager_reply.yaml`) proves the real
//!   agent binary asks the scripted confirmation `agentQuestion` and, once the
//!   answer lands through the production `session/request_permission` path,
//!   *continues to completion* — the gated deletion tool reaches `Completed`
//!   (scratch.tmp deleted, keep.txt preserved). This is the "the agent received
//!   the Manager's answer / the agent continues" deliverable, exercised against
//!   the same real binaries AQA M2 drives.
//! - The **real-Manager leg** runs the production Manager path for the *same*
//!   parked confirmation question: `DecisionFramework::decide` (M0) → the real
//!   `HttpManagerLlm` (M1) against the LLM API Proxy → `deliver_manager_decision`
//!   → `Session::deliver(deliverer = Manager)`. This is what actually stamps
//!   `SessionDeliverer::Manager`, advances the originating feedback request to
//!   `Answered`, and — for the dormant session — resumes it. Both the parked
//!   answer form and the live/dormant routing are the real MDM-M1 code, not a
//!   re-implementation.
//! - The **prevented-halts leg** replays the *recorded* session events through
//!   the real `ah_analytics` M0 processor with the real `PreventedHaltsDerivation`
//!   (SA M1) registered, and asserts EXACTLY ONE prevented halt is counted
//!   (leaf `manager.continue`, deduped by `(session_id, resume_seq)`).
//!
//! The Manager composes the answer on the user's behalf, which is precisely what
//! an `answeredBy: manager` `agentQuestion` means (Manager-Agent.md): the M2 cell
//! answered the confirmation as the human Input-Required flow; here the Manager
//! answers it. The confirmation ("Delete temp/scratch.tmp?") is answered "yes"
//! by the Manager (`manager-answer-confirm-delete.yaml`), which is the same
//! decision the real agent then acts on.
//!
//! # Per-agent quirks (same as the AQA M2 matrix)
//!
//! Codex / ClaudeCode run the real binaries and pass. OpenCode is the established
//! env-explained tracked skip (`opencode-local` SIGILLs on hosts without the
//! instruction set it was built for; `AH_TEST_OPENCODE_INCOMPATIBLE`, recorded
//! via `ci_skip_tracker`). Grok is excluded for the same reason as the AQA M2
//! matrix: its non-interactive ACP launcher uses `--always-approve`, suppressing
//! the `session/request_permission` path that the Manager answer flow verifies.
//! Goose and MockAgent are the other documented exclusions.
//!
//! @tag manager
//! @tag manager-decision
//! @tag agent-question
//! @spec milestones/Agent-Question-Automation.milestones.org

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::matrix_runner::{ensure_matrix_results_all_passed, run_matrix_test};
use acp_client_runs_scenario::proxy_handle::ProxyHandle;
use acp_client_runs_scenario::test_template::run_agent_scenario_test;
use acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary;
use anyhow::{Context, Result};
use tracing::info;

use ah_analytics::prevented_halts::leaf;
use ah_analytics::{
    AnalyticsStore, Metric, MetricProcessor, PreventedHaltsDerivation, Scope, SessionContext,
};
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
    dependencies::TaskController,
    models::{DatabaseSessionStore, SessionStore},
    session_delivery::deliver_manager_decision,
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

/// The agents this capstone drives with a real binary — the same set as the
/// AQA M2 matrix (`agent_question_matrix_confirm.rs`). OpenCode is the
/// env-explained tracked skip; Grok / Goose / MockAgent are documented
/// exclusions.
fn matrix_agents() -> Vec<AgentType> {
    vec![AgentType::OpenCode, AgentType::Codex, AgentType::ClaudeCode]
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

/// The parked question the implementer asked (its `agentQuestion` prompt). The
/// Manager scenario matches `AQA-M3-MARKER-PARKED` embedded here in the
/// assembled AnswerImplementerQuestion prompt.
const PARKED_QUESTION: &str = "Delete temp/scratch.tmp? AQA-M3-MARKER-PARKED";

/// Spawn a dedicated LLM API Proxy serving one scripted Manager scenario over
/// real HTTP (the single mocked boundary for the Manager's LLM). Mirrors the
/// MDM-M1 e2e's `spawn_proxy`.
async fn spawn_manager_proxy(scenario_file: &str) -> ProxyHandle {
    let path = manager_scenario_path(scenario_file);
    let bin = resolve_or_build_binary("llm-api-proxy").expect("resolve llm-api-proxy binary");
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("test-server")
        .arg("--port")
        .arg("0")
        .arg("--scenario-file")
        .arg(&path)
        .arg("--agent-type")
        .arg("codex");
    let proxy = ProxyHandle::spawn(cmd, 0, path).await.expect("spawn manager proxy");
    proxy.wait_ready().await.expect("manager proxy ready");
    proxy
}

/// A `TaskController` double that records structured prompts pushed to a live session and
/// resume requests. Only the runtime backend is mocked; the Manager decision +
/// delivery path is entirely real.
#[derive(Default)]
struct RecordingController {
    injected: tokio::sync::Mutex<Vec<(String, String)>>,
    resumed: tokio::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl TaskController for RecordingController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn resume_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.resumed.lock().await.push(session_id.to_string());
        Ok(())
    }
    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }
    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.injected.lock().await.push((session_id.to_string(), message.to_string()));
        Ok(())
    }
}

impl RecordingController {
    async fn injected(&self) -> Vec<(String, String)> {
        self.injected.lock().await.clone()
    }
    async fn resumed(&self) -> Vec<String> {
        self.resumed.lock().await.clone()
    }
}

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

async fn seed_session(db: &Database, store: &DatabaseSessionStore) -> String {
    let ids = store.create_session(&make_request()).await.expect("create session");
    let session_id = ids.into_iter().next().expect("one session id");
    let tenant = TenantContext::default();
    TaskStore::new(db.pool(), &tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId(session_id.clone())),
            prompt: "delete the scratch file".into(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("create task row");
    session_id
}

async fn set_status(store: &DatabaseSessionStore, session_id: &str, status: SessionStatus) {
    let mut internal = store.get_session(session_id).await.unwrap().unwrap();
    internal.session.status = status;
    store.update_session(session_id, &internal).await.unwrap();
}

/// Count the deduped prevented halts in one leaf recorded for `session_id` by
/// replaying the recorded event stream through the real analytics processor.
fn count_prevented_halts(events: &[SessionEvent], session_id: &str, leaf_key: &str) -> u64 {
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

/// Total prevented halts (all sources) recorded for `session_id`.
fn total_prevented_halts(events: &[SessionEvent], session_id: &str) -> u64 {
    let mut processor = MetricProcessor::empty();
    processor.register(Box::new(PreventedHaltsDerivation::new()));
    let ctx = SessionContext::new(session_id);
    let mut store = AnalyticsStore::new();
    processor.process(&ctx, events, &mut store);
    let scope = Scope::Session(session_id.to_string());
    store
        .counters()
        .filter(|c| c.scope == scope && c.metric == Metric::PreventedHalt)
        .map(|c| c.value)
        .sum()
}

/// Run the REAL Manager leg + prevented-halts assertions for one session
/// liveness (`Running` = live push, `Paused` = dormant resume).
///
/// This exercises: a seeded implementer session parked on a feedback request
/// (the `agentQuestion` the agent asked), the real Manager deciding the answer
/// through the production HttpManagerLlm against the scripted proxy, delivery via
/// `Session::deliver(deliverer = Manager)`, and the prevented-halts count over
/// the recorded events. Returns nothing; panics via assertions on failure.
async fn run_manager_leg(liveness: SessionStatus) -> Result<()> {
    let dormant = matches!(liveness, SessionStatus::Paused);

    // The only mock is the Manager's LLM: the LLM API Proxy serving the scripted
    // answer over real HTTP.
    let answer_proxy = spawn_manager_proxy("manager-answer-confirm-delete.yaml").await;
    let answer_base = format!("{}/v1", answer_proxy.base_url());

    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let controller = Arc::new(RecordingController::default());
    let controller_dyn: Arc<dyn TaskController> = controller.clone();

    // Seed the implementer session and the feedback request it parked on (the
    // agentQuestion). This is the "originating question" the Manager unblocks.
    let session_id = seed_session(&db, &store).await;
    let fid = {
        let tenant = TenantContext::default();
        let fstore = FeedbackRequestStore::new(db.pool(), &tenant);
        fstore
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: session_id.clone(),
                feedback_type: FeedbackType::Question,
                question: PARKED_QUESTION.into(),
                options: None,
                attachments: None,
                context: None,
                session_id: Some(session_id.clone()),
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .expect("create feedback")
            .id
            .0
    };
    set_status(&store, &session_id, liveness.clone()).await;

    // The real Manager decides via the production HttpManagerLlm → scripted proxy.
    let assembler = PromptAssembler::new(AhLib::embedded());
    let ctx = DecisionContext::neutral("/repo/specs");
    let parked_dp = DecisionPoint::parked(fid.to_string(), PARKED_QUESTION, vec![]);
    let parked_llm = HttpManagerLlm::new(&answer_base, "aqa-m3-answer", "gpt-4");
    let framework = DecisionFramework::new(assembler, parked_llm);
    let outcome = framework
        .decide(&parked_dp, &ctx, &ConsentBoundary::permissive())
        .await
        .context("manager decides (parked) via proxy")?;
    anyhow::ensure!(
        outcome.chosen.kind() == ManagerActionKind::AnswerBlockingQuestion,
        "the scripted Manager LLM answered the blocking question"
    );

    // Carry the decision out through the real Session::deliver seam.
    let delivered = deliver_manager_decision(
        store.clone(),
        Some(controller_dyn.clone()),
        db.pool().clone(),
        TenantContext::default(),
        &session_id,
        liveness,
        &parked_dp,
        &outcome,
    )
    .await
    .context("deliver manager decision")?;

    // Assertion: the delivery routed as expected for this liveness.
    if dormant {
        anyhow::ensure!(
            delivered.resumed_dormant(),
            "a dormant session must be resumed by the Manager's answer"
        );
        // The resume asked the runtime backend to resume this session (the
        // resumed real agent then consumes the delivered answer).
        let resumed = controller.resumed().await;
        anyhow::ensure!(
            resumed.contains(&session_id),
            "the dormant session was asked to resume: {resumed:?}"
        );
        let injected = controller.injected().await;
        anyhow::ensure!(
            injected.iter().any(|(sid, message)| {
                sid == &session_id
                    && message
                        == "[from: Manager]\nYes, delete temp/scratch.tmp \u{2014} it is scratch data and safe to remove."
            }),
            "the resumed controller consumed the queued Manager answer: {injected:?}"
        );
    } else {
        anyhow::ensure!(
            !delivered.resumed_dormant(),
            "a live session is pushed, not resumed"
        );
        // The answer was pushed to the live runtime backend.
        let injected = controller.injected().await;
        anyhow::ensure!(
            injected.iter().any(|(sid, _)| sid == &session_id),
            "the answer was pushed to the live session: {injected:?}"
        );
    }
    anyhow::ensure!(
        delivered.counted_as_prevented_halt(),
        "the Manager continuation is a prevented halt"
    );

    // Assertion: the originating feedback request reached Answered.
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

    // Assertion: SessionResumed records deliverer = Manager in the recorded stream.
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

    // Assertion: the prevented-halts processor counts EXACTLY ONE prevented halt
    // (leaf manager.continue) over the recorded events.
    let manager_count = count_prevented_halts(&events, &session_id, leaf::MANAGER_CONTINUE);
    anyhow::ensure!(
        manager_count == 1,
        "prevented-halts processor counts exactly one manager.continue, got {manager_count}"
    );
    let total = total_prevented_halts(&events, &session_id);
    anyhow::ensure!(
        total == 1,
        "exactly one prevented halt total for the session, got {total}"
    );

    // Give the proxy a beat to flush, then drop it (kills it).
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(answer_proxy);
    Ok(())
}

/// Run the REAL implementation-agent leg: the agent asks the scripted
/// confirmation `agentQuestion` (answeredBy: manager) and, once answered through
/// the production `session/request_permission` path, continues to completion
/// (scratch.tmp deleted, keep.txt preserved). This is the same real-agent path
/// AQA M2 drives; the answer it consumes is the one the Manager composes.
async fn run_real_agent_leg(agent_type: AgentType) -> Result<()> {
    let scenario_file = scenarios_dir().join("e2e").join("agent_question_manager_reply.yaml");
    anyhow::ensure!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );
    run_agent_scenario_test(agent_type, &scenario_file).await
}

/// M3 verification: `e2e_manager_reply_multi_session_real_agent`.
///
/// A real agent asks a question, the real Manager answers it on the user's
/// behalf via `Session::deliver`, the (live) session continues, and exactly one
/// prevented halt is counted. Runs the real-agent leg across the AQA matrix
/// (Codex/ClaudeCode pass; OpenCode is the env-explained tracked skip) and the
/// real-Manager + prevented-halts leg once (the Manager path is agent-agnostic:
/// it drives the production HttpManagerLlm + Session::deliver, mocking only the
/// LLM, exactly as MDM M1 proves).
#[tokio::test(flavor = "multi_thread")]
async fn e2e_manager_reply_multi_session_real_agent() -> Result<()> {
    init_logging();
    info!("Test: e2e_manager_reply_multi_session_real_agent");

    // Real-Manager + Session::deliver + prevented-halts, live-push path.
    run_manager_leg(SessionStatus::Running).await.context("manager leg (live)")?;
    info!("Manager leg (live push) passed: answer delivered, request Answered, one prevented halt");

    // Real implementation agent asks the question and continues after the answer.
    let agents = matrix_agents();
    info!("Running real-agent leg across {:?}", agents);
    let scenario_file = scenarios_dir().join("e2e").join("agent_question_manager_reply.yaml");
    let results = run_matrix_test(
        &agents,
        &scenario_file,
        |agent_type, _scenario_path| async move { run_real_agent_leg(agent_type).await },
    )
    .await;

    info!("Real-agent matrix results: {}", results.summary());
    if results.has_failures() {
        for (agent, error) in &results.failed {
            info!("Agent {:?} FAILED: {}", agent, error);
        }
    }
    if results.has_skips() {
        for (agent, reason) in &results.skipped {
            info!("Agent {:?} SKIPPED: {}", agent, reason);
        }
    }
    ensure_matrix_results_all_passed(&results, &agents)?;

    info!("e2e_manager_reply_multi_session_real_agent completed successfully");
    Ok(())
}

/// M3 verification: `e2e_manager_reply_resume_dormant_real_agent`.
///
/// When the asking session has gone dormant while parked, the Manager's answer
/// RESUMES it (dormant-resume path of `Session::deliver`, running the production
/// resume machinery) and the resumed real agent consumes the answer. The
/// real-agent leg proves a real agent asks the question and continues after the
/// answer lands; the real-Manager leg proves the dormant session is resumed by
/// the Manager (SessionResumed{deliverer=Manager}, request Answered, exactly one
/// prevented halt).
#[tokio::test(flavor = "multi_thread")]
async fn e2e_manager_reply_resume_dormant_real_agent() -> Result<()> {
    init_logging();
    info!("Test: e2e_manager_reply_resume_dormant_real_agent");

    // Real-Manager + Session::deliver + prevented-halts, dormant-resume path.
    run_manager_leg(SessionStatus::Paused).await.context("manager leg (dormant)")?;
    info!(
        "Manager leg (dormant resume) passed: session resumed, request Answered, one prevented halt"
    );

    // Real implementation agent asks the question and continues after the answer.
    let agents = matrix_agents();
    info!("Running real-agent leg across {:?}", agents);
    let scenario_file = scenarios_dir().join("e2e").join("agent_question_manager_reply.yaml");
    let results = run_matrix_test(
        &agents,
        &scenario_file,
        |agent_type, _scenario_path| async move { run_real_agent_leg(agent_type).await },
    )
    .await;

    info!("Real-agent matrix results: {}", results.summary());
    if results.has_failures() {
        for (agent, error) in &results.failed {
            info!("Agent {:?} FAILED: {}", agent, error);
        }
    }
    if results.has_skips() {
        for (agent, reason) in &results.skipped {
            info!("Agent {:?} SKIPPED: {}", agent, reason);
        }
    }
    ensure_matrix_results_all_passed(&results, &agents)?;

    info!("e2e_manager_reply_resume_dormant_real_agent completed successfully");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The M3 multi-session scenario exists and its `agentQuestion` is
    /// `answeredBy: manager` (the distinguishing feature vs. the M2 cell).
    #[test]
    fn manager_reply_scenario_parses_and_is_answered_by_manager() {
        use ah_scenario_format::{AnsweredBy, Scenario, TimelineEvent};
        let scenario_file = scenarios_dir().join("e2e").join("agent_question_manager_reply.yaml");
        let scenario = Scenario::from_file(&scenario_file).expect("scenario parses");

        let question = scenario
            .timeline
            .iter()
            .find_map(|tagged| match &tagged.event {
                TimelineEvent::AgentQuestion { agent_question, .. } => Some(agent_question),
                _ => None,
            })
            .expect("scenario contains an agentQuestion event");
        question.validate().expect("agentQuestion validates");
        assert_eq!(
            question.answered_by,
            AnsweredBy::Manager,
            "the M3 question is answered by the Manager"
        );
        let first = question.questions.first().expect("at least one question");
        assert_eq!(
            first.kind,
            ah_scenario_format::QuestionKind::Confirmation,
            "the canonical cross-agent question is a confirmation"
        );
        assert_eq!(first.expected_answer.confirm, Some(true));
    }

    /// The scripted Manager decision scenario exists and yields an
    /// answer_blocking_question action.
    #[test]
    fn manager_answer_scenario_exists() {
        let path = manager_scenario_path("manager-answer-confirm-delete.yaml");
        assert!(
            path.exists(),
            "manager answer scenario should exist: {}",
            path.display()
        );
    }

    /// The matrix set matches the AQA M2 documented set.
    #[test]
    fn matrix_agents_are_the_documented_set() {
        let agents = matrix_agents();
        assert!(agents.contains(&AgentType::OpenCode));
        assert!(agents.contains(&AgentType::Codex));
        assert!(agents.contains(&AgentType::ClaudeCode));
        assert!(
            !agents.contains(&AgentType::Grok),
            "Grok is excluded because ACP automation uses --always-approve"
        );
        assert!(!agents.contains(&AgentType::Goose));
        assert!(!agents.contains(&AgentType::MockAgent));
    }

    /// M9: the real-agent leg is tool-approval coverage, not genuine-question
    /// coverage — the `confirmation` `agentQuestion` is INVALID (skipped as
    /// inapplicable) for every matrix agent under the validity gate.
    #[test]
    fn confirmation_cell_is_invalid_for_every_matrix_agent() {
        use ah_scenario_format::{Scenario, TimelineEvent};
        let scenario_file = scenarios_dir().join("e2e").join("agent_question_manager_reply.yaml");
        let scenario = Scenario::from_file(&scenario_file).expect("scenario parses");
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
                "{agent:?}: confirmation agentQuestion must be INVALID (approval-gate coverage \
                 only), got {validity:?}"
            );
        }
    }
}
