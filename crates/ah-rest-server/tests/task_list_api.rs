// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    fs::{File, metadata},
    io::Write,
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    CreateTaskParams, SessionEventStore, TaskId, TaskStore, TenantContext, TenantId,
    UpdateTaskParams, test_insert_minimal_session_row,
};
use ah_rest_api_contract::{
    LogEntry, RuntimeConfig, RuntimeType, Session, SessionEvent, SessionLinks, SessionStatus,
    TaskInfo, VcsInfo, WorkspaceInfo,
};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig,
    ahr_events::AhrEventWriterRegistry,
    mock_dependencies::MockServerDependencies,
    models::{DatabaseSessionStore, InternalSession},
    state::AppState,
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::task::JoinHandle;
use uuid::Uuid;

const TEST_JWT_SECRET: &str = "test-secret-key-for-jwt-signing-do-not-use-in-production";

struct TestLog {
    path: std::path::PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-task-list-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

#[tokio::test]
async fn list_tasks_is_tenant_scoped_and_reports_unpaginated_total() {
    let mut log = TestLog::new("tenant-scoped-pagination");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "987fcdeb-51a2-3b4c-d5e6-789012345678";
    let mut state = seeded_state(tenant_a, tenant_b).await;
    let server = start_server(&mut state).await;
    let client = Client::builder().no_proxy().timeout(Duration::from_secs(10)).build().unwrap();

    let tenant_a_running = client
        .get(format!("{}/api/v1/tasks?status=running", server.base_url))
        .bearer_auth(create_jwt_token(tenant_a))
        .send()
        .await
        .expect("request tenant A tasks")
        .error_for_status()
        .expect("tenant A tasks status")
        .json::<Value>()
        .await
        .expect("tenant A tasks JSON");
    log.record(format!("tenant A running response: {tenant_a_running}"));

    let ids = task_ids(&tenant_a_running);
    assert_eq!(tenant_a_running["total"].as_i64(), Some(2));
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&"aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaa1".to_string()));
    assert!(ids.contains(&"aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaa2".to_string()));
    assert!(!ids.contains(&"bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbb1".to_string()));
    let tenant_a_task_one = task_by_id(&tenant_a_running, "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaa1");
    assert_eq!(tenant_a_task_one["session_count"].as_i64(), Some(2));
    assert_eq!(
        loop_session_ids(tenant_a_task_one),
        vec!["session-a-1".to_string(), "session-a-2".to_string()]
    );
    assert_eq!(
        task_by_id(&tenant_a_running, "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaa2")["session_count"]
            .as_i64(),
        Some(0)
    );

    let tenant_a_page = client
        .get(format!(
            "{}/api/v1/tasks?status=running&limit=1&offset=0",
            server.base_url
        ))
        .bearer_auth(create_jwt_token(tenant_a))
        .send()
        .await
        .expect("request tenant A paginated tasks")
        .error_for_status()
        .expect("tenant A paginated tasks status")
        .json::<Value>()
        .await
        .expect("tenant A paginated tasks JSON");
    log.record(format!("tenant A page response: {tenant_a_page}"));

    assert_eq!(tenant_a_page["total"].as_i64(), Some(2));
    assert_eq!(tenant_a_page["tasks"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        tenant_a_page["next_page"].as_str(),
        Some("/api/v1/tasks?status=running&limit=1&offset=1")
    );

    let tenant_b_running = client
        .get(format!("{}/api/v1/tasks?status=running", server.base_url))
        .bearer_auth(create_jwt_token(tenant_b))
        .send()
        .await
        .expect("request tenant B tasks")
        .error_for_status()
        .expect("tenant B tasks status")
        .json::<Value>()
        .await
        .expect("tenant B tasks JSON");
    log.record(format!("tenant B running response: {tenant_b_running}"));

    assert_eq!(tenant_b_running["total"].as_i64(), Some(1));
    assert_eq!(
        task_ids(&tenant_b_running),
        vec!["bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbb1".to_string()]
    );
    let tenant_b_task = task_by_id(&tenant_b_running, "bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbb1");
    assert_eq!(tenant_b_task["session_count"].as_i64(), Some(1));
    assert_eq!(
        loop_session_ids(tenant_b_task),
        vec!["session-b-1".to_string()]
    );

    server.stop().await;
}

/// A task-list row is a lifecycle projection, not a verbatim copy of the
/// persisted task status. Prove the collection and item resources use the same
/// event-authoritative projection after the session rows become stale.
///
/// @tag rest
/// @tag task-lifecycle
/// @spec specs/REST-Service/API.md#list-tasks
#[tokio::test]
async fn list_and_detail_reconcile_stale_running_tasks_from_terminal_session_history() {
    let mut log = TestLog::new("event-authoritative-lifecycle-projection");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "987fcdeb-51a2-3b4c-d5e6-789012345678";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    let base_timestamp = chrono::Utc::now().timestamp_millis() as u64 + 60_000;

    let fixtures = [
        (
            "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaa10",
            vec![
                ("session-failed", SessionStatus::Failed),
                ("session-stopped", SessionStatus::Stopped),
            ],
            "failed",
            None,
        ),
        (
            "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaa20",
            vec![("session-cancelled", SessionStatus::Cancelled)],
            "cancelled",
            None,
        ),
        (
            "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaa30",
            vec![("session-completed", SessionStatus::Completed)],
            "completed",
            None,
        ),
        (
            "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaa40",
            vec![
                ("session-mixed-completed", SessionStatus::Completed),
                ("session-mixed-running", SessionStatus::Running),
            ],
            "running",
            Some("session-mixed-running"),
        ),
        (
            "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaa50",
            vec![],
            "running",
            None,
        ),
    ];

    for (task_index, (task_id, sessions, _, _)) in fixtures.iter().enumerate() {
        seed_task(
            &state,
            tenant_a,
            task_id,
            &format!("Tenant A lifecycle fixture {task_index}"),
            "running",
            None,
        )
        .await;
        for (session_index, (session_id, terminal_status)) in sessions.iter().enumerate() {
            seed_task_session(
                &state,
                tenant_a,
                task_id,
                session_id,
                "2026-08-09T10:00:00.000Z",
            )
            .await;
            seed_event_backed_session(
                &state,
                tenant_a,
                task_id,
                session_id,
                terminal_status.clone(),
                base_timestamp + (task_index * 100 + session_index) as u64,
            )
            .await;
        }
    }

    let stopped_loop_task = "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaa60";
    let stopped_loop_session = "session-stopped-loop-running";
    let stopped_loop_workspace = tempfile::TempDir::new().expect("stopped loop workspace");
    let stopped_loop_state_dir = stopped_loop_workspace.path().join(".ah/loop-state");
    std::fs::create_dir_all(&stopped_loop_state_dir).expect("create stopped loop-state directory");
    std::fs::write(
        stopped_loop_state_dir.join("loop-state.json"),
        serde_json::json!({
            "phase": "stopped",
            "sessionIds": [stopped_loop_session],
            "activeSessionId": stopped_loop_session,
        })
        .to_string(),
    )
    .expect("write stopped loop state");
    seed_task(
        &state,
        tenant_a,
        stopped_loop_task,
        "Stopped loop phase fixture",
        "running",
        Some(stopped_loop_workspace.path().to_str().expect("UTF-8 stopped loop workspace")),
    )
    .await;
    seed_event_backed_session(
        &state,
        tenant_a,
        stopped_loop_task,
        stopped_loop_session,
        SessionStatus::Running,
        base_timestamp + 900,
    )
    .await;

    let foreign_task_id = "bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbb10";
    seed_task(
        &state,
        tenant_b,
        foreign_task_id,
        "Tenant B terminal task",
        "running",
        None,
    )
    .await;
    seed_task_session(
        &state,
        tenant_b,
        foreign_task_id,
        "session-tenant-b-failed",
        "2026-08-09T10:00:00.000Z",
    )
    .await;
    seed_event_backed_session(
        &state,
        tenant_b,
        foreign_task_id,
        "session-tenant-b-failed",
        SessionStatus::Failed,
        base_timestamp + 1_000,
    )
    .await;

    let server = start_server(&mut state).await;
    let client = Client::builder().no_proxy().timeout(Duration::from_secs(10)).build().unwrap();
    let tenant_a_token = create_jwt_token(tenant_a);
    let listed = client
        .get(format!("{}/api/v1/tasks", server.base_url))
        .bearer_auth(&tenant_a_token)
        .send()
        .await
        .expect("list tenant A tasks")
        .error_for_status()
        .expect("tenant A task list status")
        .json::<Value>()
        .await
        .expect("tenant A task list JSON");
    log.record(format!("tenant A reconciled list: {listed}"));

    assert_eq!(listed["total"].as_i64(), Some(fixtures.len() as i64 + 1));
    assert!(!task_ids(&listed).contains(&foreign_task_id.to_string()));

    for (task_id, _, expected_status, expected_active_session_id) in &fixtures {
        let list_task = task_by_id(&listed, task_id);
        let detail = client
            .get(format!("{}/api/v1/tasks/{task_id}", server.base_url))
            .bearer_auth(&tenant_a_token)
            .send()
            .await
            .expect("get tenant A task detail")
            .error_for_status()
            .expect("tenant A task detail status")
            .json::<Value>()
            .await
            .expect("tenant A task detail JSON");
        log.record(format!("task {task_id} detail: {detail}"));

        assert_eq!(list_task["status"].as_str(), Some(*expected_status));
        for field in ["status", "session_count", "updated_at", "loop_state"] {
            assert_eq!(
                list_task[field], detail[field],
                "list/detail lifecycle projection diverged for {task_id} field {field}"
            );
        }
        assert_eq!(
            list_task["loop_state"]["activeSessionId"].as_str(),
            *expected_active_session_id,
            "active session projection for {task_id}"
        );
        if expected_active_session_id.is_none() {
            assert!(
                list_task["loop_state"]["activeSessionId"].is_null(),
                "terminal task {task_id} must explicitly clear activeSessionId"
            );
        }
    }

    let stopped_list_task = task_by_id(&listed, stopped_loop_task);
    let stopped_detail = client
        .get(format!(
            "{}/api/v1/tasks/{stopped_loop_task}",
            server.base_url
        ))
        .bearer_auth(&tenant_a_token)
        .send()
        .await
        .expect("get stopped-loop task detail")
        .error_for_status()
        .expect("stopped-loop task detail status")
        .json::<Value>()
        .await
        .expect("stopped-loop task detail JSON");
    log.record(format!(
        "stopped-loop list={stopped_list_task}; detail={stopped_detail}"
    ));
    for field in ["status", "session_count", "updated_at", "loop_state"] {
        assert_eq!(
            stopped_list_task[field], stopped_detail[field],
            "list/detail stopped-loop projection diverged for {field}"
        );
    }
    assert_eq!(stopped_list_task["status"].as_str(), Some("failed"));
    assert_eq!(stopped_list_task["phase"].as_str(), Some("stopped"));
    assert!(
        stopped_list_task["loop_state"]["activeSessionId"].is_null(),
        "a stopped loop phase must override an active session and clear activeSessionId"
    );

    let first_running_page = client
        .get(format!(
            "{}/api/v1/tasks?status=running&limit=1&offset=0",
            server.base_url
        ))
        .bearer_auth(&tenant_a_token)
        .send()
        .await
        .expect("list first projected-running page")
        .error_for_status()
        .expect("first projected-running page status")
        .json::<Value>()
        .await
        .expect("first projected-running page JSON");
    let second_running_page = client
        .get(format!(
            "{}/api/v1/tasks?status=running&limit=1&offset=1",
            server.base_url
        ))
        .bearer_auth(&tenant_a_token)
        .send()
        .await
        .expect("list second projected-running page")
        .error_for_status()
        .expect("second projected-running page status")
        .json::<Value>()
        .await
        .expect("second projected-running page JSON");
    log.record(format!(
        "projected running pages: first={first_running_page} second={second_running_page}"
    ));

    assert_eq!(first_running_page["total"].as_i64(), Some(2));
    assert_eq!(second_running_page["total"].as_i64(), Some(2));
    assert_eq!(
        first_running_page["tasks"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        second_running_page["tasks"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        first_running_page["next_page"].as_str(),
        Some("/api/v1/tasks?status=running&limit=1&offset=1")
    );
    assert!(second_running_page["next_page"].is_null());
    let running_ids = task_ids(&first_running_page)
        .into_iter()
        .chain(task_ids(&second_running_page))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        running_ids,
        [
            "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaa40".to_string(),
            "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaa50".to_string(),
        ]
        .into_iter()
        .collect(),
        "pagination must be applied after event-authoritative status filtering"
    );

    let completed = client
        .get(format!("{}/api/v1/tasks?status=completed", server.base_url))
        .bearer_auth(&tenant_a_token)
        .send()
        .await
        .expect("list projected-completed tasks")
        .error_for_status()
        .expect("projected-completed status")
        .json::<Value>()
        .await
        .expect("projected-completed JSON");
    assert_eq!(completed["total"].as_i64(), Some(1));
    assert_eq!(
        task_ids(&completed),
        vec!["aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaa30".to_string()]
    );

    let foreign_detail = client
        .get(format!(
            "{}/api/v1/tasks/{foreign_task_id}",
            server.base_url
        ))
        .bearer_auth(&tenant_a_token)
        .send()
        .await
        .expect("cross-tenant task detail request");
    assert_eq!(foreign_detail.status(), reqwest::StatusCode::NOT_FOUND);

    server.stop().await;
}

/// AHR-only deployments have no durable SQL event payload to repair a stale
/// session row. The task collection and detail projections must replay the
/// configured recording and use its terminal status and timestamp.
///
/// @tag rest
/// @tag task-lifecycle
/// @tag recording
/// @spec specs/REST-Service/API.md#list-tasks
#[tokio::test]
async fn list_and_detail_reconcile_lifecycle_from_ahr_only_history() {
    let mut log = TestLog::new("ahr-only-lifecycle-projection");
    let tenant = "123e4567-e89b-12d3-a456-426614174000";
    let task_id = "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaa60";
    let session_id = "session-ahr-only-completed";
    let recordings = tempfile::TempDir::new().expect("recordings directory");
    let recordings_dir = recordings.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("create recordings directory");
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        event_storage_policy: ah_core::EventStoragePolicy::AhrOnly,
        recordings_dir: Some(recordings_dir.clone()),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    let writers = std::sync::Arc::new(AhrEventWriterRegistry::new(
        recordings_dir,
        ah_core::EventStoragePolicy::AhrOnly,
    ));
    state.session_store = std::sync::Arc::new(DatabaseSessionStore::with_ahr_writers(
        state.db.clone(),
        writers.clone(),
    ));

    seed_task(
        &state,
        tenant,
        task_id,
        "AHR-only lifecycle task",
        "running",
        None,
    )
    .await;
    seed_task_session(
        &state,
        tenant,
        task_id,
        session_id,
        "2026-08-09T10:00:00.000Z",
    )
    .await;
    let terminal_timestamp = chrono::Utc::now().timestamp_millis() as u64 + 60_000;
    writers
        .write_event(
            session_id,
            &SessionEvent::status(SessionStatus::Completed, terminal_timestamp),
            0,
        )
        .expect("write terminal AHR event");
    writers.flush_session(session_id);

    let server = start_server(&mut state).await;
    let client = Client::builder().no_proxy().timeout(Duration::from_secs(10)).build().unwrap();
    let token = create_jwt_token(tenant);
    let listed = client
        .get(format!("{}/api/v1/tasks", server.base_url))
        .bearer_auth(&token)
        .send()
        .await
        .expect("list AHR-backed task")
        .error_for_status()
        .expect("AHR-backed task list status")
        .json::<Value>()
        .await
        .expect("AHR-backed task list JSON");
    let detail = client
        .get(format!("{}/api/v1/tasks/{task_id}", server.base_url))
        .bearer_auth(&token)
        .send()
        .await
        .expect("get AHR-backed task")
        .error_for_status()
        .expect("AHR-backed task detail status")
        .json::<Value>()
        .await
        .expect("AHR-backed task detail JSON");
    let listed_task = task_by_id(&listed, task_id);
    log.record(format!(
        "AHR projection list={listed_task}; detail={detail}"
    ));

    assert_eq!(listed_task["status"].as_str(), Some("completed"));
    assert_eq!(listed_task["status"], detail["status"]);
    assert_eq!(listed_task["updated_at"], detail["updated_at"]);
    let projected_updated_at = chrono::DateTime::parse_from_rfc3339(
        listed_task["updated_at"].as_str().expect("projected updated_at"),
    )
    .expect("RFC 3339 projected updated_at");
    assert_eq!(
        projected_updated_at.timestamp_millis(),
        terminal_timestamp as i64
    );
    assert!(listed_task["loop_state"]["activeSessionId"].is_null());

    server.stop().await;
}

/// A corrupt recording belongs to one session and must not take down the
/// task-list projection for every task. Valid recordings remain authoritative,
/// while the corrupt session falls back to its persisted lifecycle state.
///
/// @tag rest
/// @tag task-lifecycle
/// @tag recording
/// @tag tenant-isolation
/// @spec specs/REST-Service/API.md#list-tasks
#[tokio::test]
async fn task_list_isolates_corrupt_ahr_recordings_per_session() {
    let mut log = TestLog::new("corrupt-ahr-recording-isolation");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "987fcdeb-51a2-3b4c-d5e6-789012345678";
    let valid_task_id = "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaad10";
    let corrupt_task_id = "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaad20";
    let foreign_task_id = "bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbd30";
    let valid_session_id = "session-valid-ahr-completed";
    let corrupt_session_id = "session-corrupt-ahr-running";
    let foreign_session_id = "session-foreign-ahr-failed";
    let recordings = tempfile::TempDir::new().expect("recordings directory");
    let recordings_dir = recordings.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("create recordings directory");
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        recordings_dir: Some(recordings_dir.clone()),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    // Keep the event store independent from the fixture writer so the valid
    // lifecycle projection proves that the handler replayed events.ahr.
    state.session_store = std::sync::Arc::new(DatabaseSessionStore::new(state.db.clone()));

    for (tenant, task_id, prompt, session_id) in [
        (tenant_a, valid_task_id, "Valid AHR task", valid_session_id),
        (
            tenant_a,
            corrupt_task_id,
            "Corrupt AHR task",
            corrupt_session_id,
        ),
        (
            tenant_b,
            foreign_task_id,
            "Foreign AHR task",
            foreign_session_id,
        ),
    ] {
        seed_task(&state, tenant, task_id, prompt, "running", None).await;
        seed_task_session(
            &state,
            tenant,
            task_id,
            session_id,
            "2026-08-09T10:00:00.000Z",
        )
        .await;
    }

    let valid_terminal_timestamp = chrono::Utc::now().timestamp_millis() as u64 + 60_000;
    let writer =
        AhrEventWriterRegistry::new(recordings_dir.clone(), ah_core::EventStoragePolicy::AhrOnly);
    for (session_id, terminal_status, timestamp) in [
        (
            valid_session_id,
            SessionStatus::Completed,
            valid_terminal_timestamp,
        ),
        (
            foreign_session_id,
            SessionStatus::Failed,
            valid_terminal_timestamp + 1,
        ),
    ] {
        writer
            .write_event(
                session_id,
                &SessionEvent::status(SessionStatus::Running, timestamp - 1_000),
                0,
            )
            .expect("write running AHR event");
        writer
            .write_event(
                session_id,
                &SessionEvent::status(terminal_status, timestamp),
                1,
            )
            .expect("write terminal AHR event");
        writer.flush_session(session_id);
    }

    let corrupt_path =
        ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, corrupt_session_id);
    std::fs::create_dir_all(corrupt_path.parent().expect("corrupt recording parent"))
        .expect("create corrupt recording directory");
    std::fs::write(&corrupt_path, [0_u8; 16]).expect("write invalid AHR magic fixture");

    let server = start_server(&mut state).await;
    let client = Client::builder().no_proxy().timeout(Duration::from_secs(10)).build().unwrap();
    let token = create_jwt_token(tenant_a);
    let response = client
        .get(format!("{}/api/v1/tasks", server.base_url))
        .bearer_auth(&token)
        .send()
        .await
        .expect("list tasks with corrupt recording");
    let status = response.status();
    let body = response.text().await.expect("task list response body");
    log.record(format!("GET /api/v1/tasks returned {status}: {body}"));
    assert_eq!(status, reqwest::StatusCode::OK, "body: {body}");
    let listed: Value = serde_json::from_str(&body).expect("task list JSON");

    assert_eq!(listed["total"].as_i64(), Some(2));
    assert_eq!(
        task_ids(&listed).into_iter().collect::<std::collections::BTreeSet<_>>(),
        [valid_task_id.to_string(), corrupt_task_id.to_string()].into_iter().collect(),
        "the foreign task must remain tenant-isolated: {listed}"
    );
    let valid_task = task_by_id(&listed, valid_task_id);
    let corrupt_task = task_by_id(&listed, corrupt_task_id);
    assert_eq!(valid_task["status"].as_str(), Some("completed"));
    assert_eq!(
        chrono::DateTime::parse_from_rfc3339(
            valid_task["updated_at"].as_str().expect("valid task updated_at")
        )
        .expect("valid task RFC 3339 updated_at")
        .timestamp_millis(),
        valid_terminal_timestamp as i64,
        "the readable recording must remain authoritative"
    );
    assert_eq!(
        loop_session_ids(valid_task),
        vec![valid_session_id.to_string()]
    );
    assert!(valid_task["loop_state"]["activeSessionId"].is_null());

    assert_eq!(
        corrupt_task["status"].as_str(),
        Some("running"),
        "an unreadable AHR must not borrow another session's terminal state"
    );
    assert_eq!(
        loop_session_ids(corrupt_task),
        vec![corrupt_session_id.to_string()],
        "session topology must remain task-local"
    );
    assert_eq!(
        corrupt_task["loop_state"]["activeSessionId"].as_str(),
        Some(corrupt_session_id)
    );

    // Detail projection shares the same reconstruction boundary and should
    // isolate the same corrupt recording rather than retaining an adjacent 500.
    let corrupt_detail_response = client
        .get(format!(
            "{}/api/v1/tasks/{corrupt_task_id}",
            server.base_url
        ))
        .bearer_auth(&token)
        .send()
        .await
        .expect("get corrupt-recording task detail");
    let detail_status = corrupt_detail_response.status();
    let detail_body =
        corrupt_detail_response.text().await.expect("corrupt task detail response body");
    log.record(format!(
        "GET /api/v1/tasks/{corrupt_task_id} returned {detail_status}: {detail_body}"
    ));
    assert_eq!(
        detail_status,
        reqwest::StatusCode::OK,
        "body: {detail_body}"
    );
    let corrupt_detail: Value =
        serde_json::from_str(&detail_body).expect("corrupt task detail JSON");
    assert_eq!(corrupt_detail["status"], corrupt_task["status"]);
    assert_eq!(corrupt_detail["loop_state"], corrupt_task["loop_state"]);

    server.stop().await;
}

/// Workspace loop state is topology input, not an authorization source. Only
/// sessions independently bound to this task and visible in the active scope
/// may affect lifecycle state or appear in the projected topology.
///
/// @tag rest
/// @tag task-lifecycle
/// @tag tenant-isolation
/// @spec specs/REST-Service/API.md#list-tasks
#[tokio::test]
async fn task_projection_rejects_forged_loop_state_session_references() {
    let mut log = TestLog::new("loop-state-session-authorization");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "987fcdeb-51a2-3b4c-d5e6-789012345678";
    let target_task = "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaab10";
    let other_task = "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaab20";
    let foreign_task = "bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbb0";
    let valid_session = "session-valid-running";
    let loop_only_session = "session-loop-only-completed";
    let other_task_session = "session-other-task-failed";
    let foreign_session = "session-foreign-tenant-failed";

    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    let workspace = tempfile::TempDir::new().expect("target workspace");
    let loop_state_dir = workspace.path().join(".ah/loop-state");
    std::fs::create_dir_all(&loop_state_dir).expect("create loop-state directory");

    seed_task(
        &state,
        tenant_a,
        target_task,
        "Target task",
        "running",
        Some(workspace.path().to_str().expect("UTF-8 workspace")),
    )
    .await;
    seed_task(&state, tenant_a, other_task, "Other task", "running", None).await;
    seed_task(
        &state,
        tenant_b,
        foreign_task,
        "Foreign task",
        "running",
        None,
    )
    .await;

    let timestamp = chrono::Utc::now().timestamp_millis() as u64 + 60_000;
    seed_event_backed_session(
        &state,
        tenant_a,
        target_task,
        valid_session,
        SessionStatus::Running,
        timestamp,
    )
    .await;
    seed_event_backed_session(
        &state,
        tenant_a,
        target_task,
        loop_only_session,
        SessionStatus::Completed,
        timestamp + 1,
    )
    .await;
    // Preserve the server's independently recorded cache binding while
    // simulating the create-race window before the SQL row is visible.
    sqlx::query("DELETE FROM sessions WHERE id = ? AND org_id = ?")
        .bind(loop_only_session)
        .bind(tenant_a)
        .execute(state.db.pool())
        .await
        .expect("hide loop-only SQL row");
    seed_event_backed_session(
        &state,
        tenant_a,
        other_task,
        other_task_session,
        SessionStatus::Failed,
        timestamp + 2,
    )
    .await;
    seed_event_backed_session(
        &state,
        tenant_b,
        foreign_task,
        foreign_session,
        SessionStatus::Failed,
        timestamp + 3,
    )
    .await;

    std::fs::write(
        loop_state_dir.join("loop-state.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "phase": "running",
            "sessionIds": [
                valid_session,
                loop_only_session,
                other_task_session,
                foreign_session,
            ],
            "activeSessionId": other_task_session,
        }))
        .expect("serialize loop state"),
    )
    .expect("write loop state");

    let server = start_server(&mut state).await;
    let client = Client::builder().no_proxy().timeout(Duration::from_secs(10)).build().unwrap();
    let token = create_jwt_token(tenant_a);
    let listed = client
        .get(format!("{}/api/v1/tasks", server.base_url))
        .bearer_auth(&token)
        .send()
        .await
        .expect("list tasks")
        .error_for_status()
        .expect("task list status")
        .json::<Value>()
        .await
        .expect("task list JSON");
    let detail = client
        .get(format!("{}/api/v1/tasks/{target_task}", server.base_url))
        .bearer_auth(&token)
        .send()
        .await
        .expect("get target task")
        .error_for_status()
        .expect("target detail status")
        .json::<Value>()
        .await
        .expect("target detail JSON");
    let target = task_by_id(&listed, target_task);
    log.record(format!(
        "authorized list target: {target}; detail: {detail}"
    ));

    for field in ["status", "session_count", "updated_at", "loop_state"] {
        assert_eq!(
            target[field], detail[field],
            "list/detail mismatch for {field}"
        );
    }
    assert_eq!(target["status"].as_str(), Some("running"));
    assert_eq!(target["session_count"].as_i64(), Some(2));
    assert_eq!(
        loop_session_ids(target),
        vec![valid_session.to_string(), loop_only_session.to_string()],
        "same-tenant cross-task and cross-tenant IDs must be removed"
    );
    assert_eq!(
        target["loop_state"]["activeSessionId"].as_str(),
        Some(valid_session),
        "a forged active ID must be replaced by the bound active session"
    );

    server.stop().await;
}

/// Corrupt durable lifecycle history must fail the projection instead of
/// silently preserving a stale persisted Running state.
///
/// @tag rest
/// @tag task-lifecycle
/// @spec specs/REST-Service/API.md#list-tasks
#[tokio::test]
async fn task_projection_reports_malformed_durable_session_history() {
    let mut log = TestLog::new("malformed-durable-session-history");
    let tenant = "123e4567-e89b-12d3-a456-426614174000";
    let task_id = "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaac10";
    let session_id = "session-malformed-history";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    state.session_store = std::sync::Arc::new(DatabaseSessionStore::new(state.db.clone()));
    seed_task(
        &state,
        tenant,
        task_id,
        "Malformed history task",
        "running",
        None,
    )
    .await;
    seed_event_backed_session(
        &state,
        tenant,
        task_id,
        session_id,
        SessionStatus::Running,
        chrono::Utc::now().timestamp_millis() as u64 + 60_000,
    )
    .await;
    SessionEventStore::new(state.db.pool())
        .append(session_id, "status", Some("{not-valid-session-event-json"))
        .await
        .expect("append malformed durable fixture");

    let server = start_server(&mut state).await;
    let client = Client::builder().no_proxy().timeout(Duration::from_secs(10)).build().unwrap();
    let token = create_jwt_token(tenant);
    for path in [
        "/api/v1/tasks".to_string(),
        format!("/api/v1/tasks/{task_id}"),
    ] {
        let response = client
            .get(format!("{}{path}", server.base_url))
            .bearer_auth(&token)
            .send()
            .await
            .expect("request malformed lifecycle projection");
        log.record(format!("{path} returned {}", response.status()));
        assert_eq!(
            response.status(),
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            "{path} must not return stale lifecycle state after event corruption"
        );
    }

    server.stop().await;
}

async fn seeded_state(tenant_a: &str, tenant_b: &str) -> AppState {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();

    seed_task(
        &state,
        tenant_a,
        "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaa1",
        "Tenant A running task one",
        "running",
        Some("/workspace/a/one"),
    )
    .await;
    seed_task(
        &state,
        tenant_a,
        "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaa2",
        "Tenant A running task two",
        "running",
        Some("/workspace/a/two"),
    )
    .await;
    seed_task(
        &state,
        tenant_a,
        "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaa3",
        "Tenant A completed task",
        "completed",
        Some("/workspace/a/done"),
    )
    .await;
    seed_task(
        &state,
        tenant_b,
        "bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbb1",
        "Tenant B running task",
        "running",
        Some("/workspace/b/one"),
    )
    .await;
    seed_task_session(
        &state,
        tenant_a,
        "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaa1",
        "session-a-2",
        "2026-07-05T01:00:00.000Z",
    )
    .await;
    seed_task_session(
        &state,
        tenant_a,
        "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaa1",
        "session-a-1",
        "2026-07-05T02:00:00.000Z",
    )
    .await;
    seed_task_session(
        &state,
        tenant_b,
        "bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbb1",
        "session-b-1",
        "2026-07-05T03:00:00.000Z",
    )
    .await;

    state
}

async fn seed_task(
    state: &AppState,
    org_id: &str,
    task_id: &str,
    prompt: &str,
    status: &str,
    workspace_path: Option<&str>,
) {
    let tenant_ctx = TenantContext::new(TenantId::new(org_id).expect("valid tenant ID"));
    let store = TaskStore::new(state.db.pool(), &tenant_ctx);
    let task_id = TaskId::from_string(task_id);
    store
        .create(&CreateTaskParams {
            id: Some(task_id.clone()),
            prompt: prompt.to_string(),
            workspace_path: workspace_path.map(ToOwned::to_owned),
            created_by_user_id: None,
        })
        .await
        .expect("create seeded task");
    store
        .update(
            &task_id,
            &UpdateTaskParams {
                status: Some(status.to_string()),
                workspace_path: workspace_path.map(ToOwned::to_owned),
            },
        )
        .await
        .expect("update seeded task");
}

async fn seed_task_session(
    state: &AppState,
    org_id: &str,
    task_id: &str,
    session_id: &str,
    started_at: &str,
) {
    test_insert_minimal_session_row(state.db.pool(), session_id, org_id)
        .await
        .expect("insert seeded session");
    sqlx::query("UPDATE sessions SET task_id = ?, started_at = ? WHERE id = ? AND org_id = ?")
        .bind(task_id)
        .bind(started_at)
        .bind(session_id)
        .bind(org_id)
        .execute(state.db.pool())
        .await
        .expect("attach seeded session to task");
}

async fn seed_event_backed_session(
    state: &AppState,
    org_id: &str,
    task_id: &str,
    session_id: &str,
    latest_status: SessionStatus,
    timestamp: u64,
) {
    let created_at = chrono::DateTime::from_timestamp_millis(timestamp as i64 - 2_000)
        .expect("fixture timestamp");
    let session = Session {
        cost: None,
        id: session_id.to_string(),
        org_id: Some(org_id.to_string()),
        project_id: None,
        task: TaskInfo {
            prompt: format!("session for {task_id}"),
            attachments: Default::default(),
            labels: Default::default(),
        },
        agent: AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "test".to_string(),
            },
            model: "test".to_string(),
            count: 1,
            settings: Default::default(),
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
            snapshot_provider: "in_place".to_string(),
            snapshot_preference: Vec::new(),
            mount_path: "/tmp/task-list-projection".to_string(),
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
        status: SessionStatus::Running,
        created_at,
        updated_at: created_at,
        started_at: Some(created_at),
        ended_at: None,
        parent_session_ids: Vec::new(),
        continues_from: None,
        forked_from: None,
        agentharborfs_branch_id: None,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        activity: Default::default(),
        description: None,
        handle: None,
        withheld: Vec::new(),
        manager: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{session_id}"),
            events: format!("/api/v1/sessions/{session_id}/events"),
            logs: format!("/api/v1/sessions/{session_id}/logs"),
        },
        priority: Default::default(),
        origin_front_end: Default::default(),
        allowed_tools: None,
    };
    let events = vec![
        SessionEvent::status(SessionStatus::Running, timestamp - 1_000),
        SessionEvent::status(latest_status, timestamp),
    ];
    state
        .session_store
        .insert_session(
            InternalSession {
                created_from_request: false,
                extensions_request: None,
                manager_request: None,
                provisioned_workspace_cleanup: None,
                session,
                logs: Vec::<LogEntry>::new(),
                events: Vec::new(),
                observed_timeline: None,
                output: None,
                fleet_assignment: None,
                completion_criteria: None,
            },
            Some(task_id.to_string()),
            None,
        )
        .await
        .expect("insert event-backed session");
    for event in events {
        state
            .session_store
            .add_session_event(session_id, event)
            .await
            .expect("append authoritative session event");
    }
}

async fn start_server(state: &mut AppState) -> RunningServer {
    state.config.bind_addr = "127.0.0.1:0".parse().expect("bind addr");
    let server = Server::with_state(state.config.clone(), state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;
    RunningServer { base_url, handle }
}

async fn wait_for_health(base_url: &str) {
    let client = Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn create_jwt_token(org_id: &str) -> String {
    let claims = Claims {
        sub: "test-user".to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org_id.to_string()),
        project_id: None,
        roles: vec!["user".to_string()],
    };

    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

fn task_ids(value: &Value) -> Vec<String> {
    value["tasks"]
        .as_array()
        .expect("tasks array")
        .iter()
        .map(|task| task["id"].as_str().expect("task ID").to_string())
        .collect()
}

fn task_by_id<'a>(value: &'a Value, task_id: &str) -> &'a Value {
    value["tasks"]
        .as_array()
        .expect("tasks array")
        .iter()
        .find(|task| task["id"].as_str() == Some(task_id))
        .expect("task in list response")
}

fn loop_session_ids(task: &Value) -> Vec<String> {
    task["loop_state"]["sessionIds"]
        .as_array()
        .expect("loop_state.sessionIds array")
        .iter()
        .map(|session_id| session_id.as_str().expect("session id string").to_string())
        .collect()
}

/// A page without a status or loop-type filter projects only its own rows, so
/// the cost of `GET /api/v1/tasks?limit=N` follows the page and not the
/// history. The observable: a task on a later page whose durable session
/// history is corrupt makes the projection of *its* page fail, and must not
/// fail the pages before it (issues/2026-11-14-get-api-v1-tasks-projects-every-
/// task-before-it-takes-the-page.org: the dashboard waited 5 to 9 s on m1).
#[tokio::test]
async fn task_list_page_projects_only_its_own_rows() {
    let mut log = TestLog::new("page-projects-only-its-rows");
    let tenant = "123e4567-e89b-12d3-a456-426614174000";
    let task_ids_in_order = [
        "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaa0001",
        "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaa0002",
        "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaa0003",
    ];
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config).await.expect("mock deps");
    let mut state = deps.into_state();
    state.session_store = std::sync::Arc::new(DatabaseSessionStore::new(state.db.clone()));
    for (index, task_id) in task_ids_in_order.iter().enumerate() {
        seed_task(&state, tenant, task_id, "Paged task", "running", None).await;
        // Distinct creation times: the listing orders by `created_at` only, so
        // tasks created within one clock tick could swap places between requests.
        sqlx::query("UPDATE tasks SET created_at = ? WHERE id = ?")
            .bind(format!("2026-07-05T0{index}:00:00.000Z"))
            .bind(task_id)
            .execute(state.db.pool())
            .await
            .expect("spread seeded task creation times");
        seed_event_backed_session(
            &state,
            tenant,
            task_id,
            &format!("session-paged-{index}"),
            SessionStatus::Running,
            chrono::Utc::now().timestamp_millis() as u64 + 60_000,
        )
        .await;
    }

    let server = start_server(&mut state).await;
    let client = Client::builder().no_proxy().timeout(Duration::from_secs(10)).build().unwrap();
    let token = create_jwt_token(tenant);
    let get = |path: String| {
        let client = client.clone();
        let url = format!("{}{path}", server.base_url);
        let token = token.clone();
        async move { client.get(url).bearer_auth(token).send().await.expect("request task page") }
    };

    // The listing order is whatever the store gives; learn it before corrupting.
    let full = get("/api/v1/tasks".to_string())
        .await
        .error_for_status()
        .expect("full listing")
        .json::<Value>()
        .await
        .expect("full listing JSON");
    let order = task_ids(&full);
    assert_eq!(order.len(), 3, "{full}");
    let last = order.last().expect("a last task").clone();
    let last_index = task_ids_in_order
        .iter()
        .position(|id| *id == last)
        .expect("the last listed task is a seeded one");
    SessionEventStore::new(state.db.pool())
        .append(
            &format!("session-paged-{last_index}"),
            "status",
            Some("{not-valid-session-event-json"),
        )
        .await
        .expect("append malformed durable fixture");

    // The first page does not hold the corrupt task: it answers, and still
    // counts the whole history.
    let first = get("/api/v1/tasks?limit=1&offset=0".to_string()).await;
    log.record(format!("first page returned {}", first.status()));
    assert_eq!(
        first.status(),
        reqwest::StatusCode::OK,
        "a page must not project the rows of later pages"
    );
    let first = first.json::<Value>().await.expect("first page JSON");
    assert_eq!(first["total"].as_i64(), Some(3));
    assert_eq!(task_ids(&first), vec![order[0].clone()]);
    assert!(first["next_page"].is_string(), "{first}");

    // The page that does hold it still reports the corruption.
    let corrupt_page = get("/api/v1/tasks?limit=1&offset=2".to_string()).await;
    assert_eq!(
        corrupt_page.status(),
        reqwest::StatusCode::INTERNAL_SERVER_ERROR
    );

    server.stop().await;
}
