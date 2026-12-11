// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Draft answer's inputs that are read from records
//! (`specs/Manager-Agent-Invocations.md` § Draft answer), through the
//! crate's public API:
//!
//! - [`session_status_of`]: the asking session's `ah session status` line,
//!   built from its session record;
//! - [`answered_by_operator`]: whether a person, not the Manager, gave an
//!   answer, decided by the durable delivery the answer went through;
//! - [`read_operator_answers`]: which answered requests are the session's.
//!
//! Mocks: none. The feedback and delivery stores are the real ones over an
//! in-memory SQLite database with the real migrations.

use std::collections::HashMap;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    CreateFeedbackRequestParams, CreateTaskParams, Database, FeedbackRequestRecord,
    FeedbackRequestStore, FeedbackType, NewSessionDelivery, SessionDeliveryCompletion,
    SessionDeliveryEvent, SessionDeliveryStore, TaskId, TaskStore, TenantContext,
};
use ah_manager_agent::decision::{answered_by_operator, read_operator_answers, session_status_of};
use ah_rest_api_contract::{
    RuntimeConfig, RuntimeType, Session, SessionActivity, SessionLinks, SessionStatus, TaskInfo,
    VcsInfo, WorkspaceInfo,
};
use chrono::{TimeZone, Utc};

/// A running local session's record with `description` and the task
/// `prompt`, last updated at 2026-12-01T10:00:00Z.
fn session(description: Option<&str>, prompt: &str) -> Session {
    Session {
        id: "session-1".to_string(),
        org_id: None,
        project_id: None,
        task: TaskInfo {
            prompt: prompt.to_string(),
            attachments: HashMap::new(),
            labels: HashMap::new(),
        },
        agent: AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: WorkspaceInfo {
            branch_id: None,
            continuous_snapshots: None,
            transport: None,
            snapshot_provider: "git".to_string(),
            snapshot_preference: Vec::new(),
            mount_path: "/tmp/workspace".to_string(),
            host: None,
            devcontainer_details: None,
            bound_clone: None,
        },
        vcs: VcsInfo {
            repo_url: None,
            branch: None,
            commit: None,
        },
        sandbox: None,
        llm_provider: None,
        allowed_tools: None,
        manager: None,
        cost: None,
        status: SessionStatus::Running,
        created_at: Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap(),
        updated_at: Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap(),
        started_at: None,
        ended_at: None,
        parent_session_ids: Vec::new(),
        continues_from: None,
        forked_from: None,
        agentharborfs_branch_id: None,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        activity: SessionActivity::default(),
        priority: Default::default(),
        origin_front_end: Default::default(),
        description: description.map(str::to_string),
        handle: None,
        withheld: Vec::new(),
        links: SessionLinks {
            self_link: "/api/v1/sessions/session-1".to_string(),
            events: "/api/v1/sessions/session-1/events".to_string(),
            logs: "/api/v1/sessions/session-1/logs".to_string(),
        },
    }
}

/// The goal is the session's description; without one, or with a blank
/// one, it is the first line of the task's prompt.
#[test]
fn the_goal_is_the_description_or_else_the_prompts_first_line() {
    let prompt = "Port the cache to SQLite\nKeep the old API working.";
    let described = session_status_of(&session(Some("Cache port, phase 2"), prompt));
    assert!(
        described.starts_with("goal: Cache port, phase 2; "),
        "{described}"
    );
    for blank in [None, Some(""), Some("  \n ")] {
        let status = session_status_of(&session(blank, prompt));
        assert!(
            status.starts_with("goal: Port the cache to SQLite; "),
            "description {blank:?}: {status}"
        );
    }
}

/// Every field the record holds is on the one line, in the order of
/// `ah session status`: the state with the activity and since when it holds
/// (RFC 3339), who it waits on, the blockers, the agent's own claim, and
/// when the record last changed.
#[test]
fn the_status_line_carries_each_field_the_record_holds() {
    let mut record = session(Some("Cache port"), "Port the cache");
    record.activity.state = Some("waiting_on_operator".to_string());
    // 2026-12-01T09:30:00Z.
    record.activity.state_since = Some(1_796_117_400_000);
    record.activity.checkpoint_blockers = Some(vec!["CI is red\non main".to_string()]);
    record.activity.failure_reason = Some("the build broke".to_string());
    record.activity.reported_outcome = Some("tests pass".to_string());
    assert_eq!(
        session_status_of(&record),
        "goal: Cache port; \
         state: running (waiting_on_operator since 2026-12-01T09:30:00+00:00); \
         waiting_on: operator; \
         blockers: CI is red on main, failure: the build broke; \
         reported outcome: tests pass (the agent's claim); \
         updated: 2026-12-01T10:00:00+00:00"
    );
}

/// A pending feedback request of the task, asking `question` in `session_id`.
async fn ask(db: &Database, session_id: &str, question: &str) -> FeedbackRequestRecord {
    FeedbackRequestStore::for_database(db, &TenantContext::default())
        .create(&CreateFeedbackRequestParams {
            task_id: "task".to_string(),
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
            questions: None,
        })
        .await
        .expect("create the request")
}

/// A database holding the task, one session and one feedback request the
/// session asked; returns the database and the request.
async fn database_with_a_request() -> (Database, FeedbackRequestRecord) {
    let db = Database::open_in_memory().await.expect("open the database");
    let tenant = TenantContext::default();
    TaskStore::new(db.pool(), &tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId("task".to_string())),
            prompt: "port the cache".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("create the task");
    // The session row a durable delivery is appended to.
    sqlx::query("INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)")
        .bind("session")
        .bind("running")
        .bind("2026-12-01T09:00:00Z")
        .bind(tenant.org_id().as_str())
        .execute(db.pool())
        .await
        .expect("insert the session");
    let request = ask(&db, "session", "Which database?").await;
    (db, request)
}

/// A durable delivery of `answer` to the session whose last event is `kind`.
fn delivery(operation_id: &str, kind: &str) -> NewSessionDelivery {
    NewSessionDelivery {
        operation_id: operation_id.to_string(),
        session_id: "session".to_string(),
        org_id: TenantContext::default().org_id().as_str().to_string(),
        message: "Use SQLite.".to_string(),
        idempotency_key: format!("{operation_id}:Use SQLite."),
        events: vec![SessionDeliveryEvent {
            kind: kind.to_string(),
            payload: "{}".to_string(),
        }],
        completion: SessionDeliveryCompletion::Direct,
    }
}

/// An answer recorded without a delivery was recorded by the store directly,
/// as only a person's answer is. A delivered answer is the person's when the
/// delivery's last event is user input, and the Manager's when it is a log
/// line; a delivery no longer on record cannot be attributed and is left out.
#[tokio::test]
async fn whose_answer_it_is_follows_the_delivery_it_went_through() {
    let (db, request) = database_with_a_request().await;
    let tenant = TenantContext::default();
    let deliveries = SessionDeliveryStore::for_database(&db, tenant.org_id().as_str());
    deliveries
        .enqueue(&delivery("op-person", "user_input"))
        .await
        .expect("enqueue the person's delivery");
    deliveries
        .enqueue(&delivery("op-manager", "log"))
        .await
        .expect("enqueue the Manager's delivery");

    let through = |operation_id: Option<&str>| {
        let mut record = request.clone();
        record.delivery_operation_id = operation_id.map(str::to_string);
        record
    };
    let cases = [
        (None, true, "recorded directly"),
        (Some("op-person"), true, "delivered as user input"),
        (
            Some("op-manager"),
            false,
            "delivered as the Manager's log line",
        ),
        (Some("op-missing"), false, "delivery no longer on record"),
    ];
    for (operation_id, operators, why) in cases {
        assert_eq!(
            answered_by_operator(&deliveries, &through(operation_id))
                .await
                .expect("the delivery store reads"),
            operators,
            "{why}"
        );
    }
}

/// The operator's answers to a session are its answered requests: a request
/// still waiting for its answer, and another session's answer, are not
/// among them.
#[tokio::test]
async fn only_the_sessions_answered_requests_are_its_operator_answers() {
    // "Which database?" stays pending.
    let (db, _pending) = database_with_a_request().await;
    let tenant = TenantContext::default();
    let feedback = FeedbackRequestStore::for_database(&db, &tenant);
    let answered = ask(&db, "session", "Which storage engine?").await;
    feedback
        .respond(answered.id, serde_json::json!("SQLite"), None, None)
        .await
        .expect("answer the session's request");
    let elsewhere = ask(&db, "other-session", "Which port?").await;
    feedback
        .respond(elsewhere.id, serde_json::json!("8080"), None, None)
        .await
        .expect("answer the other session's request");

    let answers = read_operator_answers(&db, &tenant, "session", 10)
        .await
        .expect("read the answers");
    let read: Vec<_> = answers
        .iter()
        .map(|answer| (answer.question.as_str(), answer.answer.as_str()))
        .collect();
    assert_eq!(read, [("Which storage engine?", "SQLite")]);
}
