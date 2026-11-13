// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Phase S.4 follow-on end-to-end test:
//! `RestFireDispatcher::dispatch` for the
//! `ScheduledTaskSpec::DelegatedAgentInbound` variant should POST to
//! the newly-live `/api/v1/delegated-agents/{id}/inbound` endpoint and
//! return a `DispatchOutcome` with `target_session_id = Some(...)`.
//!
//! We don't spin up the full `Runner` here -- the runner-integration
//! tests live in `ah-scheduled-tasks-runtime/tests/runner_integration.rs`
//! and they exercise the polling loop against a `StubFireDispatcher`.
//! What's new in this milestone is that the production
//! `RestFireDispatcher` now has a live REST counterpart to POST to;
//! this test boots a real `ah-rest-server` against a tempfile sqlite
//! DB, points the dispatcher at the bound address, and asserts the
//! HTTP-level handshake.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_delegated_agent_session::{SessionManager, StubSandboxProvisioner};
use ah_delegated_agent_workspace::{
    Materializer,
    stubs::{StubGitRunner, StubHttpFetcher, StubKbResolver, StubSecretResolver},
};
use ah_domain_types::delegated_agent::{
    AuditLogLevel, ContentFormat, DelegatedAgentStatus, EngagementFilter, OutboundPolicy,
    SelfReflectionScope, SessionScope, WorkspaceTemplateComponent,
};
use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{
    DEFAULT_TENANT_ID, DelegatedAgentsStore, NewDelegatedAgent, NewWorkspaceTemplate,
};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_scheduled_tasks_runtime::{FireDispatcher, RestFireDispatcher};
use chrono::Utc;

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_st_inbound_e2e_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

struct BootHarness {
    addr: String,
    serve: tokio::task::JoinHandle<()>,
    pool: sqlx::AnyPool,
    _workspace_dir: tempfile::TempDir,
}

async fn boot_server() -> BootHarness {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let workspace_dir = tempfile::tempdir().expect("ws tempdir");
    let materializer = Arc::new(Materializer::new(
        Arc::new(StubSecretResolver::new(Vec::<(&str, &[u8])>::new())),
        Arc::new(StubKbResolver::default()),
        Arc::new(StubGitRunner::default()),
        Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new())),
    ));
    let stub = Arc::new(StubSandboxProvisioner::new());
    let manager = SessionManager::new(
        Arc::new(state.db.pool().clone()),
        materializer,
        stub.clone(),
        workspace_dir.path().to_path_buf(),
        "executor-test".into(),
    );

    let pool = state.db.pool().clone();
    let mut state = state;
    state.delegated_agent_session_runtime = Some(Arc::new(manager));

    let server = Server::with_state(config.clone(), state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    BootHarness {
        addr,
        serve,
        pool,
        _workspace_dir: workspace_dir,
    }
}

impl Drop for BootHarness {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

fn make_new_agent(org_id: &str, workspace_template_id: &str) -> NewDelegatedAgent {
    NewDelegatedAgent {
        org_id: org_id.into(),
        workspace_id: "ws-1".into(),
        name: "test-agent".into(),
        purpose: "p".into(),
        created_by_ah_user_id: "user-1".into(),
        status: DelegatedAgentStatus::Active,
        sandbox_profile_id: "sp-1".into(),
        workspace_template_id: workspace_template_id.into(),
        session_scope: SessionScope::Thread,
        session_ttl_secs: 3600,
        session_max_messages: 30,
        session_max_concurrent: 5,
        ampa_adapter_installs: vec![],
        custom_tools_per_adapter: Default::default(),
        network_agnostic_tools: vec![],
        external_mcp_tools: vec![],
        self_reflection_tool_enabled: false,
        self_reflection_scope: SelfReflectionScope::OwnThreadsOnly,
        self_reflection_max_lookback_days: 30,
        feeds: vec![],
        mention_triggers: vec![],
        follow_list: vec![],
        rate_inbound_per_hour: 100,
        engagement_filter: EngagementFilter::default(),
        outbound_policy: OutboundPolicy::Autonomous,
        output_filters: vec![],
        rate_outbound_per_hour: 10,
        rate_outbound_per_day: 50,
        rate_outbound_per_target_per_day: 3,
        cost_budget_per_month_usd: 10.0,
        display_name: "d".into(),
        avatar_url: None,
        bio: None,
        cannot_impersonate: vec![],
        audit_log_level: AuditLogLevel::Summary,
        audit_retention_days: 30,
        allow_lower_tier_sandbox: false,
        allow_wildcard_egress: false,
    }
}

fn make_new_template(org_id: &str) -> NewWorkspaceTemplate {
    NewWorkspaceTemplate {
        org_id: org_id.into(),
        name: "tpl".into(),
        description: None,
        components: vec![WorkspaceTemplateComponent::LiteralFile {
            path: "AGENTS.md".into(),
            content: "# agent\n".into(),
            format: ContentFormat::Markdown,
            mode: 0o644,
        }],
        ephemeral_dirs: vec![],
        created_by_ah_user_id: "user-1".into(),
    }
}

async fn seed_agent(pool: &sqlx::AnyPool, org_id: &str) -> String {
    let store = DelegatedAgentsStore::new(pool);
    let template = store.create_template(&make_new_template(org_id)).await.expect("tpl");
    let agent = store.create_agent(&make_new_agent(org_id, &template.id)).await.expect("agent");
    agent.id
}

fn make_scheduled_task(agent_id: &str, scope_key: &str) -> ScheduledTask {
    let now = Utc::now();
    ScheduledTask {
        id: uuid::Uuid::now_v7().to_string(),
        org_id: DEFAULT_TENANT_ID.to_string(),
        name: "scheduled-inbound".to_string(),
        description: None,
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Interval {
                every_secs: 3600,
                anchor_at: None,
            },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::DelegatedAgentInbound {
            agent_id: agent_id.to_string(),
            scope_key: scope_key.to_string(),
            inbound_payload_json: serde_json::json!({
                "body": "scheduled-wake-up",
                "author_id": "@scheduler",
            }),
        },
        concurrency_policy: ConcurrencyPolicy::Allow,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention::default(),
        next_fire_at: Some(now),
        last_fire_at: None,
        last_run_state: None,
        consecutive_failure_count: 0,
        timeout_secs: None,
        notify_on_failure: false,
        created_at: now,
        updated_at: now,
        workspace_uid: None,
        repository_id: None,
        owner: None,
        retired_at: None,
    }
}

fn make_scheduled_task_run(task: &ScheduledTask) -> ScheduledTaskRun {
    let now = Utc::now();
    ScheduledTaskRun {
        id: uuid::Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: task.org_id.clone(),
        fire_at: now,
        started_at: Some(now),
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

// =====================================================================
// rest_fire_dispatcher_delegated_inbound_e2e
// =====================================================================
#[tokio::test(flavor = "multi_thread")]
async fn rest_fire_dispatcher_delegated_inbound_e2e() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;

    // Construct the production dispatcher pointed at the bound REST
    // server.  No bearer token is needed in the in-process test
    // deployment.
    let base_url = format!("http://{}/api/v1", h.addr);
    let dispatcher = RestFireDispatcher::new(base_url, None);

    let task = make_scheduled_task(&agent_id, "thread:scheduler:install-1:e2e");
    let run = make_scheduled_task_run(&task);

    // Dispatch through the production path.  Asserts:
    //   1. The HTTP handshake completes (no transport error).
    //   2. The handler returns a Success with a session_id.
    //   3. The dispatch outcome surfaces the session_id on
    //      `target_session_id`.
    let outcome = dispatcher.dispatch(&task, &run).await.expect("dispatch must succeed e2e");
    let session_id = outcome
        .target_session_id
        .as_deref()
        .expect("dispatch outcome must carry target_session_id");
    assert!(!session_id.is_empty(), "session id must be non-empty");

    // Round-trip: the row exists in the DB.
    let store = DelegatedAgentsStore::new(&h.pool);
    let row = store.get_session(session_id).await.expect("get").expect("row");
    assert_eq!(row.delegated_agent_id, agent_id);
    assert_eq!(row.scope_key, "thread:scheduler:install-1:e2e");
}

// =====================================================================
// the_server_runner_dispatches_a_delegated_inbound_fire_in_process
// =====================================================================

/// Regression for issue `2026-10-14-the-scheduled-fire-dispatcher-posts-to-port-zero`, fixed in `da0ba3f457`
/// (retired with its fix). The server's own scheduled-task runner fires a
/// due `delegated_agent_inbound` schedule; the occurrence lands on the
/// agent's session. The runner used to wrap a `RestFireDispatcher` whose base
/// URL was `http://127.0.0.1:{server_port.unwrap_or(0)}/api/v1` with the port
/// never set, so this fire failed with a transport error to port 0 and the
/// run row recorded it. It now runs the inbound route's body in process.
///
/// Nothing in this test calls a dispatcher: the schedule row is inserted due
/// and the server's runner (`Server::with_state`) picks it up, exactly as an
/// operator-created schedule is fired.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_runner_dispatches_a_delegated_inbound_fire_in_process() {
    let h = boot_server().await;
    let agent_id = seed_agent(&h.pool, DEFAULT_TENANT_ID).await;
    let scope_key = "thread:scheduler:install-1:runner";
    let task = make_scheduled_task(&agent_id, scope_key);
    let store = ah_local_db::ScheduledTasksStore::new(&h.pool);
    store.create_task(&task).await.expect("insert the due schedule");

    // The runner polls every few seconds; wait for the occurrence to settle.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let run = loop {
        let runs = store.list_runs(&task.org_id, &task.id, 10).await.expect("runs");
        if let Some(run) = runs
            .into_iter()
            .find(|run| run.target_session_id.is_some() || run.state == RunState::Failed)
        {
            break run;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the server's runner never dispatched the occurrence"
        );
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    };
    let session_id = run.target_session_id.clone().unwrap_or_else(|| {
        panic!(
            "the occurrence did not reach the agent's session: state {:?}, error {:?}",
            run.state, run.error
        )
    });
    assert_eq!(run.error, None, "the occurrence recorded an error");

    // The session it names is the agent's, for the schedule's scope key.
    let agents = DelegatedAgentsStore::new(&h.pool);
    let session = agents.get_session(&session_id).await.expect("get").expect("the session row");
    assert_eq!(session.delegated_agent_id, agent_id);
    assert_eq!(session.scope_key, scope_key);
}
