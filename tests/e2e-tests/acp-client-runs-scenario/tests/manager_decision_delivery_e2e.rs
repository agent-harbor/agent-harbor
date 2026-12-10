// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager-Decision-Making **M1** — genuine end-to-end decision delivery.
//!
//! This is the named M1 verification test
//! `e2e_manager_decision_delivered_live_and_dormant`. It drives the Manager with
//! **scripted LLM responses served by the real LLM API Proxy** (`llm-api-proxy
//! test-server`, the same scenario mechanism the acp-client-runs-scenario /
//! unified-e2e harnesses use) — the LLM/network boundary is the *only* mock:
//!
//! ```text
//!   real DecisionFramework (M0)
//!        │  assembled prompt
//!        ▼
//!   production HttpManagerLlm  ──HTTP POST /v1/chat/completions──▶  LLM API Proxy
//!        │  parsed ManagerAction                                   (scripted llmResponse)
//!        ▼
//!   ManagerDelivery::carry_out ──▶ Session::deliver(deliverer = Manager)
//!        │
//!        ├─ Live session   → pushed to the running backend (session progresses now)
//!        └─ Dormant session→ resumed; SessionResumed{deliverer = Manager} recorded
//! ```
//!
//! Both forms the Prevented-Halts metric counts are exercised: answering a
//! blocked question (dormant resume) and a turn-end continue (live push).
//!
//! @tag manager
//! @tag manager-decision
//! @spec milestones/Manager-Decision-Making.milestones.org

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use acp_client_runs_scenario::proxy_handle::ProxyHandle;
use acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary;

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

/// A `TaskController` double that records structured prompts pushed to a live
/// session. Only the runtime backend is mocked; the Manager decision path is
/// entirely real.
#[derive(Default)]
struct RecordingController {
    injected: tokio::sync::Mutex<Vec<(String, String)>>,
}

#[async_trait::async_trait]
impl TaskController for RecordingController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn resume_task(&self, _session_id: &str) -> anyhow::Result<()> {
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
}

fn scenario_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("scenarios")
        .join("manager")
        .join(name)
}

/// Spawn a dedicated LLM API Proxy for one scripted scenario. Each Manager
/// decision gets its own single-`userInputs` scenario so the proxy's
/// content-based matcher is trivially unambiguous (no cross-decision cursor
/// coupling within a shared session).
async fn spawn_proxy(scenario_file: &str) -> ProxyHandle {
    let path = scenario_path(scenario_file);
    let bin = resolve_or_build_binary("llm-api-proxy").expect("resolve llm-api-proxy binary");
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("test-server")
        .arg("--port")
        .arg("0")
        .arg("--scenario-file")
        .arg(&path)
        .arg("--agent-type")
        .arg("codex");
    let proxy = ProxyHandle::spawn(cmd, 0, path).await.expect("spawn proxy");
    proxy.wait_ready().await.expect("proxy ready");
    proxy
}

fn make_request() -> CreateTaskRequest {
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "do the work".into(),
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
            prompt: "do the work".into(),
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

/// The full M1 end-to-end: a Manager decision is pushed to a live session and
/// resumes a dormant one, with the LLM decision scripted through the proxy.
#[tokio::test]
async fn e2e_manager_decision_delivered_live_and_dormant() {
    // The only mock is the LLM/network boundary — the LLM API Proxy serving
    // scripted scenarios over real HTTP. Each decision has its own proxy +
    // single-block scenario so matching is unambiguous.
    let answer_proxy = spawn_proxy("manager-answer.yaml").await;
    let continue_proxy = spawn_proxy("manager-continue.yaml").await;
    let answer_base = format!("{}/v1", answer_proxy.base_url());
    let continue_base = format!("{}/v1", continue_proxy.base_url());

    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let controller = Arc::new(RecordingController::default());
    let controller_dyn: Arc<dyn TaskController> = controller.clone();

    let assembler = || PromptAssembler::new(AhLib::embedded());
    let ctx = DecisionContext::neutral("/repo/specs");

    // ---------------------------------------------------------------------
    // (A) DORMANT session parked on a blocking question — the Manager answers,
    //     resuming the session.
    // ---------------------------------------------------------------------
    let dormant_id = seed_session(&db, &store).await;
    let fid = {
        let tenant = TenantContext::default();
        let fstore = FeedbackRequestStore::new(db.pool(), &tenant);
        fstore
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: dormant_id.clone(),
                feedback_type: FeedbackType::Question,
                // The scenario matches this marker in the assembled prompt.
                question: "Which store to use? MDM-MARKER-PARKED".into(),
                options: None,
                attachments: None,
                context: None,
                session_id: Some(dormant_id.clone()),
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
    set_status(&store, &dormant_id, SessionStatus::Paused).await;

    let parked_dp = DecisionPoint::parked(
        fid.to_string(),
        "Which store to use? MDM-MARKER-PARKED",
        vec![],
    );
    // Production HTTP Manager LLM → the answer proxy (real HTTP, scripted reply).
    let parked_llm = HttpManagerLlm::new(&answer_base, "mdm-m1-answer", "gpt-4");
    let parked_fw = DecisionFramework::new(assembler(), parked_llm);
    let parked_outcome = parked_fw
        .decide(&parked_dp, &ctx, &ConsentBoundary::permissive())
        .await
        .expect("manager decides (parked) via proxy");
    assert_eq!(
        parked_outcome.chosen.kind(),
        ManagerActionKind::AnswerBlockingQuestion,
        "the scripted LLM answered the blocking question"
    );

    let delivered_dormant = deliver_manager_decision(
        store.clone(),
        Some(controller_dyn.clone()),
        db.pool().clone(),
        TenantContext::default(),
        &dormant_id,
        SessionStatus::Paused,
        &parked_dp,
        &parked_outcome,
    )
    .await
    .expect("deliver to dormant session");

    assert!(
        delivered_dormant.resumed_dormant(),
        "dormant session was resumed"
    );
    let dormant_events = store.get_session_events(&dormant_id).await.unwrap();
    let deliverer = dormant_events
        .iter()
        .find_map(|e| match e {
            SessionEvent::SessionResumed(r) => Some(r.deliverer),
            _ => None,
        })
        .expect("SessionResumed recorded on dormant resume");
    assert_eq!(deliverer, SessionDeliverer::Manager);
    let injected = controller.injected().await;
    let dormant_msgs: Vec<_> = injected.iter().filter(|(sid, _)| sid == &dormant_id).collect();
    assert_eq!(
        dormant_msgs.len(),
        1,
        "the resumed controller consumed one queued Manager answer"
    );
    assert_eq!(
        dormant_msgs[0].1,
        "[from: Manager]\nUse SQLite for the store."
    );
    // The originating feedback request reached Answered.
    let tenant = TenantContext::default();
    let answered = FeedbackRequestStore::new(db.pool(), &tenant)
        .get(FeedbackRequestId(fid))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answered.status, FeedbackStatus::Answered);

    // ---------------------------------------------------------------------
    // (B) LIVE session that just ended its turn — the Manager continues it; the
    //     message is pushed to the live backend (session progresses now).
    // ---------------------------------------------------------------------
    let live_id = seed_session(&db, &store).await;
    set_status(&store, &live_id, SessionStatus::Running).await;

    // The turn-end marker must reach the assembled HeartbeatDecision prompt via
    // the recent-messages slot (that template renders the implementer's recent
    // messages, not a standalone report field), so the proxy can match it.
    let turn_end_dp = DecisionPoint::turn_end(
        "Implemented the parser.",
        vec!["Implemented the parser. MDM-MARKER-TURNEND".to_string()],
    );
    let live_llm = HttpManagerLlm::new(&continue_base, "mdm-m1-continue", "gpt-4");
    let live_fw = DecisionFramework::new(assembler(), live_llm);
    let live_outcome = live_fw
        .decide(&turn_end_dp, &ctx, &ConsentBoundary::conservative())
        .await
        .expect("manager decides (turn-end) via proxy");
    assert_eq!(
        live_outcome.chosen.kind(),
        ManagerActionKind::Continue,
        "the scripted LLM continued the campaign"
    );

    let delivered_live = deliver_manager_decision(
        store.clone(),
        Some(controller_dyn.clone()),
        db.pool().clone(),
        TenantContext::default(),
        &live_id,
        SessionStatus::Running,
        &turn_end_dp,
        &live_outcome,
    )
    .await
    .expect("deliver to live session");

    assert!(
        !delivered_live.resumed_dormant(),
        "a live session is pushed, not resumed"
    );
    assert!(
        delivered_live.answered_request_id.is_none(),
        "a turn-end continue is not a feedback answer"
    );

    // The continuation reached the live runtime backend.
    let injected = controller.injected().await;
    let live_msgs: Vec<_> = injected.iter().filter(|(sid, _)| sid == &live_id).collect();
    assert_eq!(
        live_msgs.len(),
        1,
        "one continuation pushed to the live session"
    );
    // The continuation is delivered as a `Manager` participant, so it MUST
    // carry the `[from: Manager]` attribution header (Multi-Participant M2
    // deliverable 1; see specs/Multi-Participant-Sessions.md, the
    // "Manager-marked messages" section and the sender→header table). This is
    // what lets the receiving agent distinguish a Manager coordination
    // instruction from a human request in its own context.
    assert_eq!(
        live_msgs[0].1,
        "[from: Manager]\nGreat progress — please continue with the next step."
    );

    // Give the proxies a beat to flush, then let the handles drop (kills them).
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(answer_proxy);
    drop(continue_proxy);
}
