// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Work that would run without a limit of its task (its hidden paths, its
//! read-only paths, its tool allow-list) is refused by name on every way into
//! the task (`specs/Task-Orchestration-SDK.md` § "A task with limits of its
//! own"): a sub-session, a graph node, an operation, a sub-session of a task
//! that starts no agent itself, a branch, an ask, an added and a VM session.
//! A continuation is covered in `session_continuation_api.rs`, a launch and a
//! relaunch in the executor's tests.
//!
//! Every case is paired with one that no limit concerns, which is not refused
//! for one, so a server that refuses everything does not pass.
//!
//! The server runs with read-only dependencies, so no session executes and no
//! provider is reached.

use std::{collections::HashMap, io::Write as _, path::Path, sync::Arc, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SandboxConfig, SandboxMode, SessionEvent, SessionStatus, SubSessionLaunchEnvelope,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::DefaultServerDependencies,
    models::{DatabaseSessionStore, SessionStore},
    sdk_auth::SdkTokenIssuer,
};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct RunningServer {
    base_url: String,
    sdk_issuer: Arc<SdkTokenIssuer>,
    session_store: Arc<dyn SessionStore>,
    db: Arc<ah_local_db::Database>,
    handle: JoinHandle<()>,
}

/// One log file per test: what was asked and answered, named in every
/// assertion message.
struct TestLog {
    path: std::path::PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("task-limits-{name}-{}.log", std::process::id()));
        let _ = std::fs::write(&path, "");
        Self { path }
    }

    fn record(&self, line: impl std::fmt::Display) {
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&self.path) {
            let _ = writeln!(file, "{line}");
        }
    }

    fn display(&self) -> std::path::Display<'_> {
        self.path.display()
    }
}

impl RunningServer {
    fn api_url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base_url)
    }

    fn manager_token(&self, task_id: &str) -> String {
        self.sdk_issuer.mint_manager_token(task_id).expect("mint manager token")
    }

    async fn end_session(&self, session_id: &str) {
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::status(
                    SessionStatus::Completed,
                    chrono::Utc::now().timestamp_millis() as u64,
                ),
            )
            .await
            .expect("push terminal session status");
    }

    /// Overwrite what `session_id`'s stored row records of its launch.
    async fn record_config(&self, session_id: &str, config: &Value) {
        let updated = sqlx::query("UPDATE sessions SET runtime_config = ? WHERE id = ?")
            .bind(config.to_string())
            .bind(session_id)
            .execute(self.db.pool())
            .await
            .expect("write the session's stored configuration");
        assert_eq!(updated.rows_affected(), 1, "session {session_id} is stored");
    }
}

async fn stop(server: RunningServer) {
    server.handle.abort();
    let _ = server.handle.await;
}

async fn start_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        api_key: None,
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let sdk_issuer = Arc::clone(&state.sdk_tokens);
    let session_store = Arc::clone(&state.session_store);
    let db = Arc::clone(&state.db);
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });

    let http = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = http.get(&healthz).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    Ok(RunningServer {
        base_url,
        sdk_issuer,
        session_store,
        db,
        handle,
    })
}

fn claude() -> AgentChoice {
    AgentChoice {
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
    }
}

/// A task request with one Claude session, `sandbox` and `allowed_tools`.
fn task_request(
    workspace: &Path,
    sandbox: Option<SandboxConfig>,
    allowed_tools: Option<Vec<String>>,
) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "a task with limits".to_string(),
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
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox,
        secret_shielding: None,
        sudo: None,
        agents: vec![claude()],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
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
        allowed_tools,
        completion_criteria: None,
    }
}

async fn delete_session(http: &Client, server: &RunningServer, id: &str) -> anyhow::Result<()> {
    let response = http.delete(server.api_url(&format!("/sessions/{id}"))).send().await?;
    let status = response.status();
    let text = response.text().await?;
    anyhow::ensure!(
        status.is_success(),
        "DELETE /sessions/{id}: {status}: {text}"
    );
    Ok(())
}

/// The sessions `GET /tasks/{task_id}/sessions` lists.
async fn task_session_count(
    http: &Client,
    server: &RunningServer,
    task_id: &str,
) -> anyhow::Result<usize> {
    let response = http.get(server.api_url(&format!("/tasks/{task_id}/sessions"))).send().await?;
    let body: Value = response.json().await?;
    Ok(body["sessions"].as_array().map_or(0, Vec::len))
}

/// A sandbox that hides one path.
fn hiding() -> SandboxConfig {
    SandboxConfig {
        mode: Some(SandboxMode::Static),
        blacklist_paths: vec!["/srv/hidden".to_string()],
        ..Default::default()
    }
}

/// Create `request`'s task; returns its id and its own session's, whose turn
/// has ended.
async fn create(
    server: &RunningServer,
    request: &CreateTaskRequest,
) -> anyhow::Result<(String, String)> {
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let created = client.create_task(request).await?;
    let root = created.session_ids.first().cloned().expect("the task's own session");
    server.end_session(&root).await;
    Ok((created.task_id, root))
}

/// A task that hides a path and one without limits, each in a workspace of
/// its own: `(task, root)` of both.
async fn limited_and_plain(
    server: &RunningServer,
    temp: &Path,
) -> anyhow::Result<[(String, String); 2]> {
    let (limited, plain) = (temp.join("limited"), temp.join("plain"));
    std::fs::create_dir_all(&limited)?;
    std::fs::create_dir_all(&plain)?;
    std::fs::write(limited.join("a.txt"), "a\n")?;
    std::fs::write(plain.join("a.txt"), "a\n")?;
    Ok([
        create(server, &task_request(&limited, Some(hiding()), None)).await?,
        create(server, &task_request(&plain, None, None)).await?,
    ])
}

/// Send `body`, with the manager token of `task` when one is named.
async fn call(
    server: &RunningServer,
    method: Method,
    path: &str,
    task: Option<&str>,
    body: &Value,
) -> anyhow::Result<(StatusCode, String)> {
    let mut request = Client::new().request(method, server.api_url(path)).json(body);
    if let Some(task) = task {
        let token = server.manager_token(task);
        request = request
            .header("Authorization", format!("AhSdkToken {token}"))
            .header("If-Match", "*");
    }
    let response = request.send().await?;
    let status = response.status();
    Ok((status, response.text().await?))
}

async fn spawn(server: &RunningServer, task: &str) -> anyhow::Result<(StatusCode, String)> {
    let body = json!({
        "role": "implementation",
        "prompt": "a sub-session",
        "agent": { "type": "claude", "version": "latest", "settings": { "model": "sonnet" } },
        "parentSessionIds": [],
    });
    let path = format!("/tasks/{task}/sub-sessions");
    call(server, Method::POST, &path, Some(task), &body).await
}

/// The snapshot a branch of `session` starts from.
async fn snapshot(server: &RunningServer, session: &str) -> anyhow::Result<Value> {
    let request = json!({ "sessionId": session });
    let (status, body) = call(server, Method::POST, "/snapshots", None, &request).await?;
    anyhow::ensure!(status.is_success(), "a snapshot of {session}: {body}");
    let body: Value = serde_json::from_str(&body)?;
    Ok(body["id"].clone())
}

/// Branch `session` from `snapshot`, with the token of `task` or as a person.
async fn branch(
    server: &RunningServer,
    session: &str,
    snapshot: &Value,
    task: Option<&str>,
) -> anyhow::Result<(StatusCode, String)> {
    let mut body = json!({
        "snapshotId": snapshot,
        "name": format!("branch-{}", uuid::Uuid::new_v4().simple()),
        "injectedMessage": "try the other approach",
    });
    if task.is_some() {
        body["role"] = json!("reviewer");
        body["agent"] = json!("claude");
    }
    let path = format!("/sessions/{session}/branch");
    call(server, Method::POST, &path, task, &body).await
}

/// Require a refusal with `400` that names `limit`, and nothing stored.
async fn assert_refused(
    server: &RunningServer,
    log: &TestLog,
    task: &str,
    stored: usize,
    (status, body): (StatusCode, String),
    limit: &str,
) -> anyhow::Result<()> {
    log.record(format!("{limit}: {status} {body}"));
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "{limit} is not lost unsaid: {body}; log: {}",
        log.display()
    );
    assert!(
        body.contains(limit) && body.contains("limit of its task"),
        "the refusal names {limit}: {body}; log: {}",
        log.display()
    );
    assert_eq!(
        task_session_count(&Client::new(), server, task).await?,
        stored,
        "a refused start stores nothing; log: {}",
        log.display()
    );
    Ok(())
}

/// Require `answer` to be the creation of a session.
fn assert_created(log: &TestLog, what: &str, (status, body): &(StatusCode, String)) {
    log.record(format!("{what}: {status} {body}"));
    assert!(
        status.is_success(),
        "{what} is admitted: {status} {body}; log: {}",
        log.display()
    );
}

// ---------------------------------------------------------------------------
// Cases
// ---------------------------------------------------------------------------

/// A sub-session is refused under each limit a task can name, also once the
/// task's own session is deleted and only the task's contract says so.
#[tokio::test]
async fn a_sub_session_of_a_task_with_a_limit_is_refused_by_the_limits_name() -> anyhow::Result<()>
{
    let log = TestLog::new("sub-session");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let read_only = SandboxConfig {
        ro_paths: vec!["/srv/reference".to_string()],
        ..Default::default()
    };
    let read_only_workspace = SandboxConfig {
        read_only_workspace: Some(true),
        ..Default::default()
    };
    let tools = Some(vec!["Read".to_string()]);
    for (index, (sandbox, tools, limit)) in [
        (Some(hiding()), None, "sandbox.blacklist-paths"),
        (Some(read_only), None, "sandbox.ro-paths"),
        (
            Some(read_only_workspace),
            None,
            "sandbox.read-only-workspace",
        ),
        (None, tools, "allowedTools"),
    ]
    .into_iter()
    .enumerate()
    {
        let workspace = temp.path().join(format!("workspace-{index}"));
        std::fs::create_dir_all(&workspace)?;
        let (task, root) = create(&server, &task_request(&workspace, sandbox, tools)).await?;
        let answer = spawn(&server, &task).await?;
        assert_refused(&server, &log, &task, 1, answer, limit).await?;
        delete_session(&Client::new(), &server, &root).await?;
        let answer = spawn(&server, &task).await?;
        assert_refused(&server, &log, &task, 0, answer, limit).await?;
    }

    let workspace = temp.path().join("plain");
    std::fs::create_dir_all(&workspace)?;
    let (task, _) = create(&server, &task_request(&workspace, None, None)).await?;
    assert_created(&log, "a plain sub-session", &spawn(&server, &task).await?);
    stop(server).await;
    Ok(())
}

/// A stored session whose sandbox cannot be read refuses a sub-session of its
/// task: what it held is not known.
#[tokio::test]
async fn a_sub_session_is_refused_where_a_stored_sandbox_cannot_be_read() -> anyhow::Result<()> {
    let log = TestLog::new("unreadable");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let [_, (task, root)] = limited_and_plain(&server, temp.path()).await?;
    server
        .record_config(&root, &json!({ "sandbox": { "blacklist-paths": 7 } }))
        .await;
    let answer = spawn(&server, &task).await?;
    assert_refused(&server, &log, &task, 1, answer, "cannot be read").await?;

    server.record_config(&root, &json!({ "sandbox": { "mode": "dynamic" } })).await;
    assert_created(&log, "a readable sandbox", &spawn(&server, &task).await?);
    stop(server).await;
    Ok(())
}

/// A task-graph node is refused as a sub-session is: the node fails with the
/// limit's name and has no session.
#[tokio::test]
async fn a_graph_node_of_a_task_with_a_limit_is_refused() -> anyhow::Result<()> {
    let log = TestLog::new("graph-node");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let [(limited, _), (plain, _)] = limited_and_plain(&server, temp.path()).await?;
    let graph = json!({
        "nodes": [{ "id": "impl", "role": "implementation", "prompt": "Implement it." }]
    });
    for (task, sessions) in [(&limited, 1), (&plain, 2)] {
        let path = format!("/tasks/{task}/graph");
        let (status, body) = call(&server, Method::PUT, &path, Some(task), &graph).await?;
        log.record(format!("{task}: {status} {body}"));
        assert!(status.is_success(), "the plan is stored: {status} {body}");
        assert_eq!(
            body.contains("sandbox.blacklist-paths"),
            sessions == 1,
            "only the node of the limited task fails, by the limit's name: {body}; log: {}",
            log.display()
        );
        assert_eq!(
            task_session_count(&Client::new(), &server, task).await?,
            sessions,
            "a graph node starts a session only without a limit; log: {}",
            log.display()
        );
    }
    stop(server).await;
    Ok(())
}

/// A durable operation is refused as a sub-session is: it settles as failed
/// with the limit's name and has no session.
#[tokio::test]
async fn an_operation_of_a_task_with_a_limit_is_refused() -> anyhow::Result<()> {
    let log = TestLog::new("operation");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let [(limited, _), (plain, _)] = limited_and_plain(&server, temp.path()).await?;
    let operation = json!({
        "contractVersion": 1, "kind": "session", "key": "review/1",
        "role": "reviewer", "prompt": "Review it."
    });
    for (task, sessions) in [(&limited, 1), (&plain, 2)] {
        let path = format!("/tasks/{task}/operations");
        let (status, body) = call(&server, Method::POST, &path, Some(task), &operation).await?;
        log.record(format!("{task}: {status} {body}"));
        assert_eq!(
            body.contains("sandbox.blacklist-paths"),
            sessions == 1,
            "only the operation of the limited task fails, by the limit's name: {status} {body}; \
             log: {}",
            log.display()
        );
        assert_eq!(
            task_session_count(&Client::new(), &server, task).await?,
            sessions,
            "an operation starts a session only without a limit; log: {}",
            log.display()
        );
    }
    stop(server).await;
    Ok(())
}

/// A task that starts no agent itself has the limits its contract holds
/// although no session records them. Creating one with a limit is refused, so
/// the limit is written into the contract, where earlier servers stored it.
#[tokio::test]
async fn a_sub_session_of_a_task_that_starts_no_agent_is_refused_the_tasks_limit()
-> anyhow::Result<()> {
    let log = TestLog::new("no-agent");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    for limited in [true, false] {
        let mut request = task_request(&workspace, None, None);
        request.agents = Vec::new();
        request.sub_session_launch = Some(SubSessionLaunchEnvelope {
            sandbox: false,
            ..Default::default()
        });
        let created = client.create_task(&request).await?;
        assert!(
            created.session_ids.is_empty(),
            "vacuity guard: the task starts no session: {:?}",
            created.session_ids
        );
        if limited {
            let db = server.db.pool();
            let document: String =
                sqlx::query_scalar("SELECT document FROM execution_contracts WHERE task_id = ?")
                    .bind(&created.task_id)
                    .fetch_one(db)
                    .await?;
            let mut contract: ah_rest_api_contract::ExecutionContract =
                serde_json::from_str(&document)?;
            contract.fields.sandbox = Some(hiding());
            let sealed = ah_execution_profiles::admission::canonicalize(contract)
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            sqlx::query("DROP TRIGGER execution_contracts_no_update").execute(db).await?;
            let updated = sqlx::query(
                "UPDATE execution_contracts SET digest = ?, document = ? WHERE task_id = ?",
            )
            .bind(&sealed.digest)
            .bind(&sealed.canonical_json)
            .bind(&created.task_id)
            .execute(db)
            .await?;
            assert_eq!(updated.rows_affected(), 1, "the task's own contract");
        }
        let answer = spawn(&server, &created.task_id).await?;
        if limited {
            let limit = "sandbox.blacklist-paths";
            assert_refused(&server, &log, &created.task_id, 0, answer, limit).await?;
        } else {
            assert_created(&log, "a sub-session of a plain task", &answer);
        }
    }
    stop(server).await;
    Ok(())
}

/// A branch the task's token starts is refused under a limit of the task,
/// whichever session it branches: here one that records no limit itself.
#[tokio::test]
async fn a_branch_by_the_tasks_token_is_refused_the_tasks_limit() -> anyhow::Result<()> {
    let log = TestLog::new("token-branch");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let [(limited, root), (plain, plain_root)] = limited_and_plain(&server, temp.path()).await?;
    let limit = "sandbox.blacklist-paths";
    let point = snapshot(&server, &root).await?;
    let answer = branch(&server, &root, &point, Some(&limited)).await?;
    assert_refused(&server, &log, &limited, 1, answer, limit).await?;
    server.record_config(&root, &json!({})).await;
    let answer = branch(&server, &root, &point, Some(&limited)).await?;
    assert_refused(&server, &log, &limited, 1, answer, limit).await?;

    let point = snapshot(&server, &plain_root).await?;
    let answer = branch(&server, &plain_root, &point, Some(&plain)).await?;
    assert_created(&log, "a branch in a plain task", &answer);
    stop(server).await;
    Ok(())
}

/// A person's branch runs under what its parent records: it is admitted from
/// a session that records every limit of the task and refused from one that
/// does not.
#[tokio::test]
async fn a_persons_branch_is_refused_from_a_session_without_the_tasks_limit() -> anyhow::Result<()>
{
    let log = TestLog::new("person-branch");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let [(limited, root), _] = limited_and_plain(&server, temp.path()).await?;
    let point = snapshot(&server, &root).await?;
    let answer = branch(&server, &root, &point, None).await?;
    assert_created(&log, "a branch that keeps the limit", &answer);
    let stored = task_session_count(&Client::new(), &server, &limited).await?;

    server.record_config(&root, &json!({})).await;
    let answer = branch(&server, &root, &point, None).await?;
    let limit = "sandbox.blacklist-paths";
    assert_refused(&server, &log, &limited, stored, answer, limit).await?;
    stop(server).await;
    Ok(())
}

/// An ask runs agents no limit of the task bounds, so it is refused under
/// one, also once the task's own session is deleted. Its schema is unusable, so
/// the ask in the plain task is refused for that and reaches no provider.
#[tokio::test]
async fn an_ask_in_a_task_with_a_limit_is_refused() -> anyhow::Result<()> {
    let log = TestLog::new("ask");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let [(limited, root), (plain, _)] = limited_and_plain(&server, temp.path()).await?;
    delete_session(&Client::new(), &server, &root).await?;
    let ask = json!({ "prompt": "what is it?", "schema": { "type": 7 } });
    let answer = call(&server, Method::POST, "/ask", Some(&limited), &ask).await?;
    let limit = "sandbox.blacklist-paths";
    assert_refused(&server, &log, &limited, 0, answer, limit).await?;

    let (status, body) = call(&server, Method::POST, "/ask", Some(&plain), &ask).await?;
    log.record(format!("plain: {status} {body}"));
    assert!(
        body.contains("ask schema") && !body.contains("limit of its task"),
        "an ask in a plain task is judged on its own: {status} {body}; log: {}",
        log.display()
    );
    stop(server).await;
    Ok(())
}

/// `POST /sessions` with `task` and `workspace`.
async fn add(
    server: &RunningServer,
    task: &str,
    workspace: &Path,
) -> anyhow::Result<(StatusCode, String)> {
    let body = json!({
        "task_id": task,
        "prompt": "a session added to the task",
        "workspace_path": workspace.to_string_lossy(),
        "agent": serde_json::to_value(claude())?,
    });
    call(server, Method::POST, "/sessions", None, &body).await
}

/// A session a caller adds to a task with a limit is refused.
#[tokio::test]
async fn a_session_added_to_a_task_with_a_limit_is_refused() -> anyhow::Result<()> {
    let log = TestLog::new("added");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let [(limited, _), (plain, _)] = limited_and_plain(&server, temp.path()).await?;
    let answer = add(&server, &limited, &temp.path().join("limited")).await?;
    let limit = "sandbox.blacklist-paths";
    assert_refused(&server, &log, &limited, 1, answer, limit).await?;

    let answer = add(&server, &plain, &temp.path().join("plain")).await?;
    assert_created(&log, "a session added to a plain task", &answer);
    stop(server).await;
    Ok(())
}

/// A session a caller adds to a task works inside the task's workspace: the
/// workspace itself and a folder in it are admitted; another folder, one
/// whose name only begins alike and one reached with `..` are refused.
#[tokio::test]
async fn a_session_added_outside_the_tasks_workspace_is_refused() -> anyhow::Result<()> {
    let log = TestLog::new("outside");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let [_, (plain, _)] = limited_and_plain(&server, temp.path()).await?;
    let workspace = temp.path().join("plain");
    std::fs::create_dir_all(workspace.join("inside"))?;
    std::fs::create_dir_all(temp.path().join("plain-2"))?;
    for path in [
        temp.path().join("limited"),
        temp.path().join("plain-2"),
        workspace.join("inside/../../limited"),
    ] {
        let (status, body) = add(&server, &plain, &path).await?;
        log.record(format!("{}: {status} {body}", path.display()));
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{} is outside: {body}; log: {}",
            path.display(),
            log.display()
        );
        assert!(
            body.contains("outside the workspace of the task"),
            "the refusal says why: {body}; log: {}",
            log.display()
        );
    }
    for path in [workspace.clone(), workspace.join("inside")] {
        assert_created(
            &log,
            "a session in the task's workspace",
            &add(&server, &plain, &path).await?,
        );
    }
    stop(server).await;
    Ok(())
}

/// A session still queued keeps its sandbox and its tool list in its row,
/// where a server that did not create it (another process, or this one after
/// a restart) reads them for the launch.
#[tokio::test]
async fn a_queued_session_read_from_its_row_keeps_its_limits() -> anyhow::Result<()> {
    let log = TestLog::new("queued-row");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let tools = vec!["Read".to_string()];
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let request = task_request(&workspace, Some(hiding()), Some(tools.clone()));
    let created = client.create_task(&request).await?;
    let root = created.session_ids.first().expect("the task's own session");

    let reader = DatabaseSessionStore::new(Arc::clone(&server.db));
    let read = reader.get_session(root).await?.expect("the stored session").session;
    log.record(serde_json::to_string(&read)?);
    assert_eq!(
        read.status,
        SessionStatus::Queued,
        "vacuity guard: the session has not started; log: {}",
        log.display()
    );
    assert_eq!(
        read.sandbox.map(|sandbox| sandbox.blacklist_paths),
        Some(hiding().blacklist_paths),
        "the row keeps the sandbox; log: {}",
        log.display()
    );
    assert_eq!(
        read.allowed_tools,
        Some(tools),
        "the row keeps the tool list; log: {}",
        log.display()
    );
    stop(server).await;
    Ok(())
}

/// A VM session launched for a task with a limit is refused: its request
/// carries no limit into the guest. No launcher is configured, so the launch
/// for the plain task gets as far as that and boots nothing.
#[tokio::test]
async fn a_vm_session_of_a_task_with_a_limit_is_refused() -> anyhow::Result<()> {
    let log = TestLog::new("vm-session");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path()).await?;
    let [(limited, _), (plain, _)] = limited_and_plain(&server, temp.path()).await?;
    let launch = |task: &str| {
        json!({
            "vm_orchestrator": "tart",
            "vm_name": "task-limits-vm",
            "agent": "claude",
            "prompt": "a VM session of the task",
            "task_id": task,
            "server_url": "https://127.0.0.1:9443",
            "server_ca_pin_sha256": "0123456789abcdef",
            "enrollment_timeout_ms": 1_000,
        })
    };
    let path = "/vm-sessions/launch";
    let answer = call(&server, Method::POST, path, None, &launch(&limited)).await?;
    let limit = "sandbox.blacklist-paths";
    assert_refused(&server, &log, &limited, 1, answer, limit).await?;

    let (status, body) = call(&server, Method::POST, path, None, &launch(&plain)).await?;
    log.record(format!("plain: {status} {body}"));
    assert!(
        status.is_success() && body.contains("no VmSessionLauncher configured"),
        "a VM session of a plain task reaches the launcher: {status} {body}; log: {}",
        log.display()
    );
    stop(server).await;
    Ok(())
}
