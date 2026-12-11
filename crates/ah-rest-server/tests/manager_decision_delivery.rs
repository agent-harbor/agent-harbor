// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager-Decision-Making **M1** — Decision Delivery via the Session
//! abstraction.
//!
//! This is the named M1 verification test `test_manager_answer_marks_feedback_answered`.
//! It exercises the real production wiring end-to-end at the REST-server layer:
//!
//! 1. A real `DatabaseSessionStore` (in-memory SQLite) holds a session bound to
//!    a pending feedback request.
//! 2. The Manager decides via the **real M0 `DecisionFramework`** driven by a
//!    scripted LLM boundary (`ScriptedManagerLlm` — the only mocked boundary,
//!    the unit-layer analogue of the LLM API Proxy `llmResponse` mechanism).
//! 3. The chosen `answer_blocking_question` action is carried out through
//!    `deliver_manager_decision`, which routes it through the unified
//!    `Session::deliver` seam with `deliverer = Manager`.
//! 4. We assert the originating feedback request reaches `Answered` and that a
//!    `SessionResumed` event with `deliverer = Manager` was recorded — exactly
//!    the signal the Prevented-Halts metric reads.
//!
//! @tag manager
//! @tag manager-decision
//! @spec milestones/Manager-Decision-Making.milestones.org

use std::sync::Arc;

use ah_lib_loader::AhLib;
use ah_local_db::{
    CreateFeedbackRequestParams, CreateTaskParams, Database, FeedbackRequestFilter,
    FeedbackRequestStore, FeedbackStatus, FeedbackType, SessionDeliveryState, SessionDeliveryStore,
    TaskId, TaskStore, TenantContext,
};
use ah_manager_agent::decision::{
    ConsentBoundary, DecisionFramework, DecisionPoint, ManagerActionKind, ManagerSituation,
    PromptAssembler, ScriptedManagerLlm,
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

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

/// A `TaskController` double that records structured (live-push) messages and
/// succeeds on resume. The mocked boundary here is the *runtime backend*, not
/// the Manager's decision-making.
#[derive(Default)]
struct RecordingController {
    injected: tokio::sync::Mutex<Vec<(String, String)>>,
    resumed: tokio::sync::Mutex<Vec<String>>,
}

/// Models a live recorder/one-turn runtime with no structured follow-up
/// consumer: the trait's default readiness and send methods refuse a
/// structured turn, and the message is delivered over the terminal instead.
#[derive(Default)]
struct RecorderOnlyController {
    terminal: tokio::sync::Mutex<Vec<(String, String)>>,
}

#[async_trait::async_trait]
impl TaskController for RecorderOnlyController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        self.terminal.lock().await.push((session_id.to_string(), message.to_string()));
        Ok(())
    }
}

impl RecorderOnlyController {
    async fn terminal(&self) -> Vec<(String, String)> {
        self.terminal.lock().await.clone()
    }
}

/// A live session the store still reports as running but which has neither a
/// structured consumer nor a recorder connection, so nothing can reach it.
struct UnreachableSessionController;

#[async_trait::async_trait]
impl TaskController for UnreachableSessionController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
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

/// Open a unique file-backed SQLite database.
///
/// A per-test file (rather than `:memory:`) avoids the process-wide
/// `cache=shared` in-memory schema that races when nextest runs the tests in
/// this binary concurrently.
async fn open_db() -> (tempfile::TempDir, Arc<Database>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite:{}", dir.path().join("state.sqlite").display());
    let db = Database::open(&url, &ah_local_db::PoolConfig::default())
        .await
        .expect("open db");
    (dir, Arc::new(db))
}

/// Set a session's persisted status (Paused = Dormant, Running = Live).
async fn set_status(store: &DatabaseSessionStore, session_id: &str, status: SessionStatus) {
    let mut internal = store.get_session(session_id).await.unwrap().unwrap();
    internal.session.status = status;
    store.update_session(session_id, &internal).await.unwrap();
}

/// Create a task row (feedback FK) + a session bound to it, returning the
/// generated session id. The task id is set equal to the session id so the
/// feedback request binds cleanly to the same unit of work.
async fn seed_session(db: &Database, store: &DatabaseSessionStore) -> String {
    let ids = store.create_session(&make_request()).await.expect("create session");
    let session_id = ids.into_iter().next().expect("one session id");

    let tenant = TenantContext::default();
    let task_store = TaskStore::new(db.pool(), &tenant);
    task_store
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

async fn create_pending_feedback(
    db: &Database,
    task_id: &str,
    session_id: &str,
    question: &str,
) -> i64 {
    let tenant = TenantContext::default();
    let store = FeedbackRequestStore::new(db.pool(), &tenant);
    let record = store
        .create(&CreateFeedbackRequestParams {
            questions: None,
            task_id: task_id.to_string(),
            feedback_type: FeedbackType::Question,
            question: question.to_string(),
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
        .expect("create feedback");
    record.id.0
}

async fn feedback_status(db: &Database, fid: i64) -> FeedbackStatus {
    let tenant = TenantContext::default();
    let store = FeedbackRequestStore::new(db.pool(), &tenant);
    store.get(ah_local_db::FeedbackRequestId(fid)).await.unwrap().unwrap().status
}

/// Run the real M0 decision framework with a scripted LLM to get an
/// `answer_blocking_question` outcome for a parked session.
async fn decide_answer(
    decision_point: &DecisionPoint,
    answer: &str,
) -> ah_manager_agent::decision::DecisionOutcome {
    let llm = ScriptedManagerLlm::new().with(
        ManagerSituation::AnswerImplementerQuestion,
        format!(r#"{{"action":"answer_blocking_question","answer":"{answer}"}}"#),
    );
    let fw = DecisionFramework::new(PromptAssembler::new(AhLib::embedded()), llm);
    let ctx = ah_manager_agent::decision::DecisionContext::neutral("/repo/specs");
    fw.decide(decision_point, &ctx, &ConsentBoundary::permissive())
        .await
        .expect("decide")
}

/// M1 verification: answering a blocking question advances the originating
/// feedback request to `Answered` and records `SessionResumed{deliverer=Manager}`.
#[tokio::test]
async fn test_manager_answer_marks_feedback_answered() {
    let mut log = FailureLog::new("manager-decision-delivery", "answer-marks-feedback");
    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let controller = Arc::new(RecordingController::default());

    let session_id = seed_session(&db, &store).await;
    let fid = create_pending_feedback(&db, &session_id, &session_id, "Which database?").await;

    // The session has gone Dormant while parked on the feedback request.
    set_status(&store, &session_id, SessionStatus::Paused).await;

    let dp = DecisionPoint::parked(fid.to_string(), "Which database?", vec![]);
    let outcome = decide_answer(&dp, "Use SQLite.").await;
    log.record(format_args!(
        "chosen_action={:?} may_act={}",
        outcome.chosen.kind(),
        outcome.may_act()
    ));
    assert_eq!(
        outcome.chosen.kind(),
        ManagerActionKind::AnswerBlockingQuestion
    );
    assert!(outcome.may_act(), "permissive boundary allows the answer");

    let delivery = deliver_manager_decision(
        store.clone(),
        Some(controller.clone()),
        db.pool().clone(),
        TenantContext::default(),
        &session_id,
        SessionStatus::Paused,
        &dp,
        &outcome,
    )
    .await;
    let operation_id = ah_local_db::stable_session_delivery_operation_id(
        TenantContext::default().org_id().as_str(),
        &session_id,
        "feedback",
        &fid.to_string(),
    );
    let operation = SessionDeliveryStore::new(db.pool())
        .get(&operation_id)
        .await
        .expect("read durable manager operation");
    log.record(format_args!(
        "delivery={delivery:?} operation={operation:?}"
    ));
    let delivered = delivery.expect("deliver manager decision");
    log.record(format_args!(
        "resumed_dormant={} answered_request_id={:?}",
        delivered.resumed_dormant(),
        delivered.answered_request_id
    ));

    // The delivery resumed the dormant session (a prevented halt).
    assert!(delivered.resumed_dormant(), "dormant delivery resumes");
    assert_eq!(
        delivered.answered_request_id.as_deref(),
        Some(fid.to_string().as_str())
    );

    // (1) The originating feedback request reached Answered.
    let persisted_feedback_status = feedback_status(&db, fid).await;
    log.record(format_args!(
        "feedback_status={persisted_feedback_status:?}"
    ));
    assert_eq!(
        persisted_feedback_status,
        FeedbackStatus::Answered,
        "the blocking question is resolved"
    );
    assert_eq!(
        operation.expect("durable manager operation exists").state,
        SessionDeliveryState::Delivered,
        "feedback, history, and durable operation finalize together"
    );

    // (2) A SessionResumed event with deliverer = Manager was recorded.
    let events = store.get_session_events(&session_id).await.unwrap();
    log.record(format_args!("events={events:?}"));
    let deliverer = events
        .iter()
        .find_map(|e| match e {
            SessionEvent::SessionResumed(r) => Some(r.deliverer),
            _ => None,
        })
        .expect("a SessionResumed event was recorded");
    assert_eq!(deliverer, SessionDeliverer::Manager);
    let resume_index = events
        .iter()
        .position(|event| matches!(event, SessionEvent::SessionResumed(_)))
        .expect("resume event position");
    let manager_message_index = events
        .iter()
        .position(|event| {
            matches!(
                event,
                SessionEvent::Log(entry)
                    if String::from_utf8_lossy(&entry.message)
                        == "manager: [from: Manager]\nUse SQLite."
            )
        })
        .expect("dormant Manager message uses Manager attribution");
    assert!(
        resume_index < manager_message_index,
        "resume lifecycle must precede the delivered Manager message: {events:?}"
    );
    assert!(
        events.iter().all(|event| !matches!(
            event,
            SessionEvent::Log(entry)
                if String::from_utf8_lossy(&entry.message)
                    == "user: [from: Manager]\nUse SQLite."
        )),
        "dormant Manager delivery must not be mislabeled as user input: {events:?}"
    );
    let resumed = controller.resumed.lock().await.clone();
    let injected = controller.injected().await;
    log.record(format_args!("controller_resumed={resumed:?}"));
    assert_eq!(resumed, vec![session_id.clone()]);
    assert_eq!(
        injected,
        vec![(
            session_id.to_string(),
            "[from: Manager]\nUse SQLite.".to_string()
        )],
        "the resumed controller must consume the queued Manager answer"
    );
}

/// A Manager answer to a **live** session whose one-turn launcher registered no
/// structured-prompt consumer still resolves the question it is unblocking:
/// the answer travels over the session's terminal.
///
/// `specs/Manager-Agent.md` says the Manager "does **not** need to know whether
/// the agent's process is still alive: if the session is **`Live`**, the
/// message is pushed", and that "the answer is recorded against the originating
/// feedback request so its lifecycle (`Answered`) and the session timeline stay
/// consistent".
#[tokio::test]
async fn manager_answer_to_live_session_without_prompt_consumer_reaches_the_terminal() {
    let mut log = FailureLog::new(
        "manager-decision-delivery",
        "live-answer-delivered-through-terminal",
    );
    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_id = seed_session(&db, &store).await;
    let fid = create_pending_feedback(&db, &session_id, &session_id, "Which database?").await;
    set_status(&store, &session_id, SessionStatus::Running).await;
    let before = store.get_session_events(&session_id).await.expect("read initial history");

    let dp = DecisionPoint::parked(fid.to_string(), "Which database?", vec![]);
    let outcome = decide_answer(&dp, "Use SQLite.").await;
    let controller = Arc::new(RecorderOnlyController::default());
    let result = deliver_manager_decision(
        store.clone(),
        Some(controller.clone()),
        db.pool().clone(),
        TenantContext::default(),
        &session_id,
        SessionStatus::Running,
        &dp,
        &outcome,
    )
    .await;
    let terminal = controller.terminal().await;
    let status = feedback_status(&db, fid).await;
    let operation_id = ah_local_db::stable_session_delivery_operation_id(
        TenantContext::default().org_id().as_str(),
        &session_id,
        "feedback",
        &fid.to_string(),
    );
    let operation = SessionDeliveryStore::new(db.pool())
        .get(&operation_id)
        .await
        .expect("read durable manager operation")
        .expect("durable manager operation exists");
    let after = store.get_session_events(&session_id).await.expect("read answered history");
    log.record(format_args!(
        "result={result:?}\nfeedback_status={status:?}\noperation={operation:?}\n\
         terminal={terminal:?}\nevents_before={before:?}\nevents_after={after:?}"
    ));

    let delivered = result.expect("a live answer without a consumer still resolves the request");
    assert!(
        !delivered.resumed_dormant(),
        "a live session is pushed, not resumed"
    );
    assert_eq!(
        delivered.answered_request_id.as_deref(),
        Some(fid.to_string().as_str())
    );
    assert_eq!(status, FeedbackStatus::Answered);
    assert_eq!(operation.state, SessionDeliveryState::Delivered);
    assert!(
        after.len() > before.len(),
        "the acknowledged answer publishes durable Manager history: {after:?}"
    );
    assert!(
        after.iter().any(|event| matches!(
            event,
            SessionEvent::Log(entry)
                if String::from_utf8_lossy(&entry.message) == "manager: [from: Manager]\nUse SQLite."
        )),
        "the answer is recorded with Manager attribution: {after:?}"
    );
    assert_eq!(
        terminal,
        vec![(
            session_id.clone(),
            "[from: Manager]\nUse SQLite.".to_string()
        )],
        "the answer must actually reach the agent through its terminal"
    );
}

/// A Manager *continue* to a live session with neither a structured-prompt
/// consumer nor a recorder connection has no transport at all, so it keeps the
/// stable rejection and writes no durable history.
///
/// This is the remaining refusal under the liveness-agnostic contract: the
/// message could not be delivered by any route, and a delivery that did not
/// happen must never become history.
#[tokio::test]
async fn manager_continue_to_unreachable_live_session_is_rejected_without_history() {
    let mut log = FailureLog::new(
        "manager-decision-delivery",
        "unreachable-continue-writes-no-history",
    );
    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let session_id = seed_session(&db, &store).await;
    set_status(&store, &session_id, SessionStatus::Running).await;
    let before = store.get_session_events(&session_id).await.expect("read initial history");

    let llm = ScriptedManagerLlm::new().with(
        ManagerSituation::HeartbeatDecision,
        r#"{"action":"continue","message":"please continue"}"#,
    );
    let fw = DecisionFramework::new(PromptAssembler::new(AhLib::embedded()), llm);
    let dp = DecisionPoint::turn_end("Implemented the parser.", vec![]);
    let ctx = ah_manager_agent::decision::DecisionContext::neutral("/repo/specs");
    let outcome = fw.decide(&dp, &ctx, &ConsentBoundary::conservative()).await.expect("decide");

    let result = deliver_manager_decision(
        store.clone(),
        Some(Arc::new(UnreachableSessionController)),
        db.pool().clone(),
        TenantContext::default(),
        &session_id,
        SessionStatus::Running,
        &dp,
        &outcome,
    )
    .await;
    let after = store.get_session_events(&session_id).await.expect("read rejected history");
    log.record(format_args!(
        "result={result:?}\nevents_before={before:?}\nevents_after={after:?}"
    ));

    assert!(matches!(
        result,
        Err(ah_rest_server::error::ServerError::StructuredPromptUnavailable(_))
    ));
    assert_eq!(
        after, before,
        "a rejected Manager steer must not create durable history"
    );
}

/// A Manager decision is *pushed* to a Live session (no resume, no feedback
/// mutation on the continue path) and reaches the runtime as the Manager.
#[tokio::test]
async fn test_manager_continue_pushed_to_live_session() {
    let (_dir, db) = open_db().await;
    let store = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let controller = Arc::new(RecordingController::default());
    let controller_dyn: Arc<dyn TaskController> = controller.clone();

    let session_id = seed_session(&db, &store).await;
    set_status(&store, &session_id, SessionStatus::Running).await;

    // A turn-end "please continue" from the real framework.
    let llm = ScriptedManagerLlm::new().with(
        ManagerSituation::HeartbeatDecision,
        r#"{"action":"continue","message":"please continue"}"#,
    );
    let fw = DecisionFramework::new(PromptAssembler::new(AhLib::embedded()), llm);
    let dp = DecisionPoint::turn_end("Implemented the parser.", vec![]);
    let ctx = ah_manager_agent::decision::DecisionContext::neutral("/repo/specs");
    let outcome = fw.decide(&dp, &ctx, &ConsentBoundary::conservative()).await.expect("decide");

    let delivered = deliver_manager_decision(
        store.clone(),
        Some(controller_dyn),
        db.pool().clone(),
        TenantContext::default(),
        &session_id,
        SessionStatus::Running,
        &dp,
        &outcome,
    )
    .await
    .expect("deliver manager decision");

    assert!(
        !delivered.resumed_dormant(),
        "a live session is pushed, not resumed"
    );
    assert!(
        delivered.answered_request_id.is_none(),
        "a turn-end continue is not a feedback answer"
    );

    // The continuation reached the runtime backend as an injected message.
    let injected = controller.injected().await;
    assert_eq!(injected.len(), 1);
    assert_eq!(injected[0].0, session_id);
    assert_eq!(injected[0].1, "[from: Manager]\nplease continue");

    // MDM M4: a turn-end steer of a session that had ended its turn awaiting
    // direction is a prevented halt even though the process was still live and
    // the delivery pushed (did not resume a dormant process). The live push must
    // still record a `SessionResumed{deliverer=Manager}` so the Prevented-Halts
    // metric counts the continuation.
    assert!(
        delivered.counted_as_prevented_halt(),
        "a live turn-end steer is counted as a prevented halt"
    );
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
    assert_eq!(
        manager_resumes, 1,
        "the live-awaiting turn-end steer recorded exactly one Manager SessionResumed"
    );

    // No pending feedback existed, so none was mutated.
    let tenant = TenantContext::default();
    let fstore = FeedbackRequestStore::new(db.pool(), &tenant);
    let all = fstore
        .list(&FeedbackRequestFilter {
            task_id: Some(session_id.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(all.is_empty(), "no feedback requests were created");
}
