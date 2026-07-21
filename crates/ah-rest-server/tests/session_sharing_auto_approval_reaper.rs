// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M9 (WS10)** — auto-approval-after-delay reaper e2e test.
//!
//! `ApprovalPolicy::AutoAfterDelay` resolves to `AutoApproveAfterDelay` and the
//! proposal is held (`hold_reason = "auto_after_delay"`), but the immediate
//! approve path never touches it. This test exercises the missing background
//! timer: the `AutoApprovalReapHandler`, on fire, finds pending
//! `auto_after_delay` proposals whose delay has lapsed and auto-approves +
//! delivers each through the SAME approve→deliver path the human approve handler
//! uses (recording the auto-approval in the audit trail). It asserts:
//!
//! - a proposal whose delay has **lapsed** is approved, delivered to the agent
//!   with nested attribution, and audited;
//! - a proposal whose delay has **not** lapsed is left pending, undelivered;
//! - an **always-hold** (`await_human`) proposal is untouched.
//!
//! @tag session-sharing
//! @tag multi-participant
//! @tag e2e
//! @spec specs/Public/Session-Sharing.md
//! @spec specs/Public/Session-Sharing.milestones.org

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    AuditEventStore, DEFAULT_TENANT_ID, NewSessionSuggestion, SessionSuggestionStore, TenantContext,
};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::scheduled_task_system_handlers::{
    AUTO_APPROVAL_REAP_KIND, AutoApprovalReapHandler, auto_approval_reap_build_payload,
};
use ah_rest_server::state::AppState;
use ah_scheduled_tasks_runtime::fire_dispatcher::{SystemTaskHandler, SystemTaskOutcome};
use async_trait::async_trait;
use chrono::Utc;

/// Recording live-delivery backend: captures every `inject_message` per session
/// so the test can prove exactly what reaches (and does NOT reach) the agent.
#[derive(Default)]
struct RecordingController {
    injected: Mutex<HashMap<String, Vec<String>>>,
}

impl RecordingController {
    fn injected_for(&self, session_id: &str) -> Vec<String> {
        self.injected.lock().unwrap().get(session_id).cloned().unwrap_or_default()
    }
}

#[async_trait]
impl TaskController for RecordingController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn resume_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        self.injected
            .lock()
            .unwrap()
            .entry(session_id.to_string())
            .or_default()
            .push(message.to_string());
        Ok(())
    }
}

fn make_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        tenant_id: None,
        project_id: None,
        prompt: "moderated driving".into(),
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
            settings: HashMap::new(),
            display_name: Some("sonnet".into()),
            acp_stdio_launch_command: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        manager: None,
        extras: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
    }
}

async fn build_state() -> (AppState, Arc<RecordingController>) {
    let config = ServerConfig {
        database_path: ":memory:".to_string(),
        ..Default::default()
    };
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    let controller = Arc::new(RecordingController::default());
    state.task_controller = Some(controller.clone());
    (state, controller)
}

async fn create_running_session(state: &AppState) -> String {
    let store = state.session_store.clone();
    let ids = store.create_session(&make_task_request()).await.expect("create");
    let session_id = ids.first().cloned().expect("id");
    let mut internal = store.get_session(&session_id).await.unwrap().expect("session exists");
    internal.session.status = SessionStatus::Running;
    store.update_session(&session_id, &internal).await.unwrap();
    session_id
}

/// Persist a pending proposal directly in the store, choosing the hold_reason and
/// created_at (unix secs) so we can control which proposals the reaper sees.
async fn insert_held(
    state: &AppState,
    session_id: &str,
    id: &str,
    display: &str,
    body: &str,
    hold_reason: &str,
    created_at: i64,
) {
    let store = SessionSuggestionStore::new(state.db.pool());
    store
        .create(&NewSessionSuggestion {
            id: id.to_string(),
            session_id: session_id.to_string(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            grant_id: None,
            suggester_id: display.to_lowercase(),
            suggester_kind: "collaborator".to_string(),
            suggester_display: display.to_string(),
            suggester_trust: "trusted".to_string(),
            category: None,
            body: body.to_string(),
            hold_reason: Some(hold_reason.to_string()),
            correlated_notification_id: None,
            created_at,
        })
        .await
        .expect("insert held proposal");
}

fn reaper_task(delay_secs: u64) -> ScheduledTask {
    let now = Utc::now();
    ScheduledTask {
        id: "system-auto-approval-reap".into(),
        tenant_id: DEFAULT_TENANT_ID.into(),
        name: "system.auto_approval_reap.periodic".into(),
        description: None,
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Interval {
                every_secs: 60,
                anchor_at: None,
            },
            timezone: "UTC".into(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: auto_approval_reap_build_payload(delay_secs),
        },
        concurrency_policy: ConcurrencyPolicy::Forbid,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention::default(),
        next_fire_at: None,
        last_fire_at: None,
        last_run_state: None,
        consecutive_failure_count: 0,
        timeout_secs: None,
        notify_on_failure: false,
        created_at: now,
        updated_at: now,
    }
}

fn reaper_run() -> ScheduledTaskRun {
    let now = Utc::now();
    ScheduledTaskRun {
        id: "run".into(),
        scheduled_task_id: "system-auto-approval-reap".into(),
        tenant_id: DEFAULT_TENANT_ID.into(),
        fire_at: now,
        started_at: None,
        ended_at: None,
        state: RunState::Pending,
        target_session_id: None,
        target_task_id: None,
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: None,
        created_at: now,
    }
}

async fn status_of(state: &AppState, id: &str) -> String {
    let store = SessionSuggestionStore::new(state.db.pool());
    store.get(id, DEFAULT_TENANT_ID).await.unwrap().expect("row").status
}

/// The reaper auto-approves + delivers a delay-lapsed proposal, leaves a
/// not-yet-lapsed proposal pending, and never touches an always-hold proposal.
#[tokio::test]
async fn reaper_auto_approves_only_lapsed_auto_after_delay_proposals() {
    let (state, controller) = build_state().await;
    let session_id = create_running_session(&state).await;

    let now = Utc::now().timestamp();
    let delay_secs: u64 = 300;

    // Lapsed: created an hour ago, auto_after_delay → due.
    insert_held(
        &state,
        &session_id,
        "lapsed",
        "Dana",
        "run the fast test subset first",
        "auto_after_delay",
        now - 3600,
    )
    .await;
    // Fresh: created just now, auto_after_delay → NOT yet due.
    insert_held(
        &state,
        &session_id,
        "fresh",
        "Dana",
        "also bump the timeout",
        "auto_after_delay",
        now,
    )
    .await;
    // Always-hold: old, but await_human → the reaper must never touch it.
    insert_held(
        &state,
        &session_id,
        "human",
        "Erin",
        "delete the whole test suite",
        "await_human",
        now - 3600,
    )
    .await;

    let handler = AutoApprovalReapHandler::new(state.clone());
    let outcome = handler
        .try_handle(
            &reaper_task(delay_secs),
            &reaper_run(),
            &auto_approval_reap_build_payload(delay_secs),
        )
        .await
        .expect("reaper handled");

    let SystemTaskOutcome::Handled { metadata } = outcome else {
        panic!("expected Handled");
    };
    let meta = metadata.expect("metadata");
    assert_eq!(meta["kind"], AUTO_APPROVAL_REAP_KIND);
    assert_eq!(
        meta["due"], 1,
        "only the lapsed auto_after_delay proposal is due"
    );
    assert_eq!(meta["approved"], 1);
    assert_eq!(meta["errors"], 0);

    // The lapsed proposal is now Approved and delivered with nested attribution
    // through the real approve→deliver path (approver = the auto-approval policy).
    assert_eq!(status_of(&state, "lapsed").await, "approved");
    let injected = controller.injected_for(&session_id);
    assert!(
        injected.iter().any(|m| m.contains("fast test subset")
            && m.contains("(suggested), approved by")
            && m.contains("auto-approval policy")),
        "the lapsed proposal is delivered with auto-approval attribution; got {injected:?}"
    );

    // The fresh proposal is left pending and undelivered.
    assert_eq!(status_of(&state, "fresh").await, "pending");
    assert!(
        !injected.iter().any(|m| m.contains("bump the timeout")),
        "a not-yet-lapsed proposal must not be delivered"
    );

    // The always-hold proposal is untouched.
    assert_eq!(status_of(&state, "human").await, "pending");
    assert!(
        !injected.iter().any(|m| m.contains("delete the whole test suite")),
        "an always-hold proposal must never be auto-approved"
    );

    // Exactly one delivery reached the agent.
    assert_eq!(
        injected.iter().filter(|m| m.contains("(suggested), approved by")).count(),
        1
    );

    // The auto-approval is recorded in the audit trail.
    let tenant = TenantContext::default();
    let audit = AuditEventStore::new(state.db.pool(), &tenant);
    let events = audit.list_by_session(&session_id).await.expect("audit list");
    assert!(
        events.iter().any(|e| e.path.starts_with("suggest:auto_approve:lapsed")),
        "the delay-lapsed auto-approval must be audited; got {:?}",
        events.iter().map(|e| e.path.clone()).collect::<Vec<_>>()
    );

    // A second sweep is a no-op: the lapsed proposal is already decided, and the
    // fresh one is still inside its delay.
    let outcome2 = handler
        .try_handle(
            &reaper_task(delay_secs),
            &reaper_run(),
            &auto_approval_reap_build_payload(delay_secs),
        )
        .await
        .expect("second sweep");
    let SystemTaskOutcome::Handled { metadata: meta2 } = outcome2 else {
        panic!("expected Handled");
    };
    assert_eq!(
        meta2.unwrap()["due"],
        0,
        "no proposals due on the second sweep"
    );
}

/// A non-sentinel payload passes through so the dispatcher falls back to the
/// regular REST dispatch (the reaper must not claim real user tasks).
#[tokio::test]
async fn reaper_passes_through_non_sentinel_payload() {
    let (state, _controller) = build_state().await;
    let handler = AutoApprovalReapHandler::new(state.clone());
    let payload = serde_json::json!({"kind": "user.task"});
    let outcome = handler
        .try_handle(&reaper_task(300), &reaper_run(), &payload)
        .await
        .expect("handled");
    assert!(matches!(outcome, SystemTaskOutcome::NotHandled));
}
