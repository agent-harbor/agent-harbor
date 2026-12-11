// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bounded smoke tests for the TUI's remote REST integration.
//!
//! `scripts/manual-test-remote.py` remains the explicit operator entry point
//! for interactive and live-process testing. The default suite exercises the
//! same REST create/list contract against a real local Rust server with
//! deterministic mock dependencies, without depending on Python, Cargo
//! subprocesses, or prebuilt binaries.

use std::{
    collections::HashMap,
    fs::File,
    io::Write,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use ah_core::{RemoteRepositoriesEnumerator, RepositoriesEnumerator, RestApiClient};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    BranchInfo, CreateTaskRequest, FilterQuery, RepoConfig, RepoMode, Repository, RuntimeConfig,
    RuntimeType, SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use anyhow::{Context, Result, anyhow, ensure};
use async_trait::async_trait;
use futures::stream;
use tokio::task::JoinHandle;
use url::Url;

const INTERNAL_TEST_BUDGET: Duration = Duration::from_secs(20);
const HEALTH_BUDGET: Duration = Duration::from_secs(5);
const SHUTDOWN_BUDGET: Duration = Duration::from_secs(2);
const TEST_TENANT_ID: &str = "00000000-0000-0000-0000-000000000000";

struct TestLog {
    file: File,
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let root = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
        let dir = root.join("test-logs/ah-tui");
        std::fs::create_dir_all(&dir).expect("create ah-tui test log directory");
        let timestamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos();
        let path = dir.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        let file = File::create(&path).expect("create remote smoke test log");
        Self { file, path }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write remote smoke test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.file.flush();
            let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
        }
    }
}

struct RunningServer {
    addr: SocketAddr,
    handle: Option<JoinHandle<()>>,
}

impl RunningServer {
    async fn stop(mut self) -> Result<()> {
        let mut handle = self.handle.take().expect("server task handle");
        handle.abort();
        let join_result = match tokio::time::timeout(SHUTDOWN_BUDGET, &mut handle).await {
            Ok(Err(error)) if error.is_cancelled() => Ok(()),
            Ok(join) => Err(anyhow!("server task exited unexpectedly: {join:?}")),
            Err(error) => Err(anyhow!(
                "server task did not stop within shutdown budget: {error}"
            )),
        };

        let release_result =
            tokio::time::timeout(SHUTDOWN_BUDGET, tokio::net::TcpListener::bind(self.addr))
                .await
                .context("listener cleanup exceeded shutdown budget")
                .and_then(|result| {
                    result.context("server listener was not released during cleanup")
                });
        match (join_result, release_result) {
            (Ok(()), Ok(rebound)) => {
                drop(rebound);
                Ok(())
            }
            (Err(join), Ok(rebound)) => {
                drop(rebound);
                Err(join)
            }
            (Ok(()), Err(release)) => Err(release),
            (Err(join), Err(release)) => Err(anyhow!(
                "{join:#}; listener release also failed: {release:#}"
            )),
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

async fn start_mock_rest_server(log: &mut TestLog) -> RunningServer {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("loopback bind address"),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let dependencies = MockServerDependencies::new(config.clone())
        .await
        .expect("construct deterministic REST dependencies");
    let server = Server::with_state(config, dependencies.into_state())
        .await
        .expect("construct REST server");
    let bound = server.bind().await.expect("bind REST server");
    let addr = bound.local_addr();
    log.record(format!("server bound to {addr}"));
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("REST server should run");
    });
    RunningServer {
        addr,
        handle: Some(handle),
    }
}

async fn exercise_remote_rest(server: &RunningServer, log: &mut TestLog) -> Result<()> {
    let health_url = format!("http://{}/api/v1/healthz", server.addr);
    tokio::time::timeout(HEALTH_BUDGET, async {
        loop {
            if reqwest::get(&health_url)
                .await
                .is_ok_and(|response| response.status().is_success())
            {
                return Ok::<(), anyhow::Error>(());
            }
            ensure!(
                !server.handle.as_ref().context("server task handle")?.is_finished(),
                "REST server exited before becoming healthy"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .context("REST health check exceeded its internal budget")??;
    log.record("health endpoint returned success");

    let base_url = format!("http://{}", server.addr);
    let client = RestClient::from_url(&base_url, AuthConfig::default()).context("REST client")?;
    let request = sample_task_request();

    let created = client.create_task(&request).await.context("POST /api/v1/tasks")?;
    log.record(format!("create-task response: {created:?}"));
    ensure!(
        !created.task_id.is_empty(),
        "created task ID must not be empty"
    );
    ensure!(
        created.session_ids.len() == 1,
        "one requested agent must create exactly one session, got {:?}",
        created.session_ids
    );
    ensure!(
        matches!(
            created.status,
            SessionStatus::Queued | SessionStatus::Running
        ),
        "new task should remain active, got {:?}",
        created.status
    );
    let session_id = created.session_ids[0].clone();
    ensure!(
        created.links.self_link == format!("/api/v1/sessions/{session_id}"),
        "create-task response did not link to the created session: {:?}",
        created.links
    );
    ensure!(
        created.links.events == format!("/api/v1/sessions/{session_id}/events"),
        "create-task response events link did not identify the created session"
    );
    ensure!(
        created.links.logs == format!("/api/v1/sessions/{session_id}/logs"),
        "create-task response logs link did not identify the created session"
    );
    log.record(format!(
        "created task {} with session {session_id} and status {:?}",
        created.task_id, created.status
    ));

    let mut excluded_request = sample_task_request();
    excluded_request.project_id = Some("other-remote-smoke-project".into());
    let excluded = client
        .create_task(&excluded_request)
        .await
        .context("POST /api/v1/tasks for filter-control session")?;
    ensure!(
        excluded.session_ids.len() == 1 && excluded.session_ids[0] != session_id,
        "filter-control task must create a distinct session, got {:?}",
        excluded.session_ids
    );
    log.record(format!(
        "created filter-control task {} with session {}",
        excluded.task_id, excluded.session_ids[0]
    ));

    let sessions = client
        .list_sessions(Some(&FilterQuery {
            org_id: request.org_id.clone(),
            project_id: request.project_id.clone(),
            ..FilterQuery::default()
        }))
        .await
        .context("GET /api/v1/sessions")?;
    log.record(format!("filtered session-list response: {sessions:?}"));
    ensure!(
        sessions.items.len() == 1,
        "tenant/project filter must return only the created session, got {:?}",
        sessions.items.iter().map(|session| &session.id).collect::<Vec<_>>()
    );
    ensure!(
        sessions.total == Some(1) && sessions.next_page.is_none(),
        "filtered listing pagination metadata was inconsistent: total={:?}, next_page={:?}",
        sessions.total,
        sessions.next_page
    );
    let session = &sessions.items[0];
    ensure!(
        session.id == session_id,
        "filtered session listing returned the wrong session"
    );
    ensure!(
        session.org_id == request.org_id,
        "filtered session tenant did not round-trip"
    );
    ensure!(
        session.project_id == request.project_id,
        "filtered session project did not round-trip"
    );
    ensure!(
        session.task.prompt == request.prompt
            && session.task.labels.get("origin") == request.labels.get("origin"),
        "filtered session task fields did not round-trip"
    );
    ensure!(
        session.runtime.runtime_type == RuntimeType::Local,
        "filtered session runtime did not round-trip"
    );
    ensure!(
        matches!(
            session.status,
            SessionStatus::Queued | SessionStatus::Running
        ),
        "new remote session should remain active, got {:?}",
        session.status
    );
    ensure!(
        session.links.self_link == format!("/api/v1/sessions/{session_id}"),
        "session self link did not identify the created session"
    );
    ensure!(
        session.links.events == format!("/api/v1/sessions/{session_id}/events"),
        "session events link did not identify the created session"
    );
    ensure!(
        session.links.logs == format!("/api/v1/sessions/{session_id}/logs"),
        "session logs link did not identify the created session"
    );
    log.record(format!(
        "filtered listing returned only {session_id} with status {:?}",
        session.status
    ));
    Ok(())
}

fn sample_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: Some(TEST_TENANT_ID.into()),
        project_id: Some("remote-smoke-project".into()),
        prompt: "Exercise the remote TUI REST contract".into(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(Url::parse("https://github.com/agent-harbor/demo-repo.git").expect("URL")),
            branch: Some("main".into()),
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
            display_name: Some("Remote smoke agent".into()),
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
        labels: HashMap::from([("origin".into(), "remote-smoke-test".into())]),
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

/// Verifies the default remote smoke path exercises REST and cleans up well
/// inside nextest's outer timeout.
#[tokio::test]
async fn manual_remote_smoke_rest() {
    let started = Instant::now();
    let mut log = TestLog::new("manual-remote-smoke-rest");
    let server = start_mock_rest_server(&mut log).await;
    let exercise = tokio::time::timeout(
        INTERNAL_TEST_BUDGET,
        exercise_remote_rest(&server, &mut log),
    )
    .await;
    let cleanup = server.stop().await;
    if cleanup.is_ok() {
        log.record("server task stopped and listener port was released");
    }

    match (exercise, cleanup) {
        (Ok(Ok(())), Ok(())) => {}
        (Ok(Err(error)), Ok(())) => panic!("remote REST smoke exercise failed: {error:#}"),
        (Err(error), Ok(())) => panic!(
            "remote REST smoke exercise exceeded its {INTERNAL_TEST_BUDGET:?} budget: {error}"
        ),
        (Ok(Ok(())), Err(cleanup)) => panic!("remote REST smoke cleanup failed: {cleanup:#}"),
        (Ok(Err(error)), Err(cleanup)) => {
            panic!("remote REST smoke exercise failed: {error:#}; cleanup also failed: {cleanup:#}")
        }
        (Err(error), Err(cleanup)) => panic!(
            "remote REST smoke exercise exceeded its {INTERNAL_TEST_BUDGET:?} budget: {error}; cleanup also failed: {cleanup:#}"
        ),
    }

    assert!(
        started.elapsed() < INTERNAL_TEST_BUDGET + SHUTDOWN_BUDGET,
        "REST exercise and cleanup exceeded their combined strict budgets"
    );
}

#[derive(Clone, Default)]
struct RecordingClient {
    list_repositories_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl RestApiClient for RecordingClient {
    async fn create_task(
        &self,
        _request: &ah_rest_api_contract::CreateTaskRequest,
    ) -> Result<ah_rest_api_contract::CreateTaskResponse, Box<dyn std::error::Error + Send + Sync>>
    {
        panic!("create_task should not be called in repository enumerator test");
    }

    async fn stream_session_events(
        &self,
        _session_id: &str,
    ) -> Result<
        std::pin::Pin<
            Box<
                dyn futures::Stream<
                        Item = Result<
                            ah_rest_api_contract::SessionEvent,
                            Box<dyn std::error::Error + Send + Sync>,
                        >,
                    > + Send,
            >,
        >,
        Box<dyn std::error::Error + Send + Sync>,
    > {
        Ok(Box::pin(stream::empty()))
    }

    async fn list_sessions(
        &self,
        _filters: Option<&ah_rest_api_contract::FilterQuery>,
    ) -> Result<ah_rest_api_contract::SessionListResponse, Box<dyn std::error::Error + Send + Sync>>
    {
        panic!("list_sessions should not be called in repository enumerator test");
    }

    async fn list_repositories(
        &self,
        _tenant_id: Option<&str>,
        _project_id: Option<&str>,
    ) -> Result<Vec<Repository>, Box<dyn std::error::Error + Send + Sync>> {
        self.list_repositories_calls.fetch_add(1, Ordering::SeqCst);
        let repo = Repository {
            id: "r1".into(),
            display_name: "demo/repo1".into(),
            scm_provider: "github".into(),
            remote_url: Url::parse("https://github.com/demo/repo1")?,
            default_branch: "main".into(),
            last_used_at: None,
        };
        Ok(vec![repo])
    }

    async fn get_repository_branches(
        &self,
        _repository_id: &str,
    ) -> Result<Vec<BranchInfo>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(vec![BranchInfo {
            name: "main".into(),
            is_default: true,
            last_commit: Some("abc123".into()),
        }])
    }

    async fn save_draft_task(
        &self,
        _draft_id: &str,
        _description: &str,
        _repository: &str,
        _branch: &str,
        _agents: &[ah_domain_types::AgentChoice],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        panic!("save_draft_task should not be called in repository enumerator test");
    }

    async fn stop_session(
        &self,
        _session_id: &str,
        _reason: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        panic!("stop_session should not be called in repository enumerator test");
    }

    async fn get_repository_files(
        &self,
        _repository_id: &str,
    ) -> Result<Vec<ah_rest_api_contract::RepositoryFile>, Box<dyn std::error::Error + Send + Sync>>
    {
        panic!("get_repository_files should not be called in repository enumerator test");
    }
}

/// Verifies RemoteRepositoriesEnumerator calls REST client list_repositories.
#[tokio::test]
async fn remote_repositories_enumerator_invokes_rest_client() {
    let client = RecordingClient::default();
    let enumerator =
        RemoteRepositoriesEnumerator::new(client.clone(), "http://127.0.0.1:3000".into());

    let repos = enumerator.list_repositories().await;

    assert_eq!(
        client.list_repositories_calls.load(Ordering::SeqCst),
        1,
        "expected list_repositories to be invoked exactly once"
    );
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0].name, "demo/repo1");
    assert_eq!(repos[0].default_branch, "main");
}
