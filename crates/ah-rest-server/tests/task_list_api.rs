// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    fs::{File, metadata},
    io::Write,
    time::Duration,
};

use ah_local_db::{
    CreateTaskParams, TaskId, TaskStore, TenantContext, TenantId, UpdateTaskParams,
    test_insert_minimal_session_row,
};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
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
    tenant_id: Option<String>,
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
    tenant_id: &str,
    task_id: &str,
    prompt: &str,
    status: &str,
    workspace_path: Option<&str>,
) {
    let tenant_ctx = TenantContext::new(TenantId::new(tenant_id).expect("valid tenant ID"));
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
    tenant_id: &str,
    task_id: &str,
    session_id: &str,
    started_at: &str,
) {
    test_insert_minimal_session_row(state.db.pool(), session_id, tenant_id)
        .await
        .expect("insert seeded session");
    sqlx::query("UPDATE sessions SET task_id = ?, started_at = ? WHERE id = ? AND tenant_id = ?")
        .bind(task_id)
        .bind(started_at)
        .bind(session_id)
        .bind(tenant_id)
        .execute(state.db.pool())
        .await
        .expect("attach seeded session to task");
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

fn create_jwt_token(tenant_id: &str) -> String {
    let claims = Claims {
        sub: "test-user".to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        tenant_id: Some(tenant_id.to_string()),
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
