// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M13d (N4f/N4g): integration tests for the daemon's `PrepareWorkspace`
//! RPC in local and remote modes.
//!
//! Spins up an in-process daemon hooked to `GenericLocalTaskManager`,
//! drives `prepare_workspace` for a temp git repo with two parallel
//! tasks, and asserts that both calls return distinct workspace paths
//! that exist on disk. The test exercises the full
//! `RpcTaskManager::prepare_workspace` → `serve_control_socket` →
//! `prepare_workspace_local` → `ah branch create` chain (M17).
//!
//! Acceptance:
//! - N4a: PrepareWorkspace RPC payload round-trips and the daemon
//!   dispatches it.
//! - N4b: local-mode dispatcher reuses the existing `ah agent workspace
//!   prepare` flow (which wraps `prepare_workspace_with_fallback`) and
//!   returns `host_handle = Local`.
//! - N4f: two parallel calls produce two distinct workspace paths.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use std::time::SystemTime;

use ah_core::local_task_manager::GenericLocalTaskManager;
use ah_core::task_manager::{
    SaveDraftResult, SessionEvent, TaskLaunchParams, TaskLaunchResult, TaskStopResult,
};
use ah_core::task_manager::{StartingPoint, TaskManager};
use ah_core::workspace_prep::{
    CleanupWorkspaceRequestPayload, HostHandle, PrepareWorkspaceRequestPayload, PreparedWorkspace,
};
use ah_core::{AgentExecutionConfig, WorkingCopyMode};
use ah_domain_types::{AgentChoice, TaskExecution, TaskInfo};
use ah_server::rpc::client::RpcTaskManager;
use ah_server::rpc::server::{
    RemoteWorkspaceProxy, serve_control_socket, serve_control_socket_with_remote,
};
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use tokio::net::TcpListener;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::timeout;

/// SC23 B1: build a per-test `GenericLocalTaskManager` whose SQLite
/// database lives inside a fresh tempdir, so two tests running in
/// parallel never race on the process-global default DB path.
///
/// The returned `TempDir` MUST outlive the manager; tests bind it to
/// `_db_tmp` so the directory survives until the test returns.
async fn fresh_task_manager() -> (Arc<GenericLocalTaskManager>, tempfile::TempDir) {
    let db_tmp = tempfile::tempdir().expect("db tmpdir");
    let db_path = db_tmp.path().join("state.db");
    let url = format!("sqlite:{}", db_path.display());
    let tm = GenericLocalTaskManager::new_with_db_path(
        AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        },
        None,
        &url,
    )
    .await
    .expect("create LocalTaskManager with per-test db");
    (Arc::new(tm), db_tmp)
}

struct ServerHarness {
    socket_path: PathBuf,
    _tmp: tempfile::TempDir,
}

async fn spawn_server<TM: TaskManager + 'static>(tm: Arc<TM>) -> ServerHarness {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let socket_path = tmp.path().join("daemon.sock");
    let listener = UnixListener::bind(&socket_path).expect("bind unix listener");

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let tm_for_conn = tm.clone();
            tokio::spawn(async move {
                let _ = serve_control_socket(tm_for_conn, stream).await;
            });
        }
    });

    ServerHarness {
        socket_path,
        _tmp: tmp,
    }
}

async fn connect_client(harness: &ServerHarness) -> Arc<RpcTaskManager> {
    let stream = UnixStream::connect(&harness.socket_path)
        .await
        .expect("connect to test daemon socket");
    RpcTaskManager::connect(stream).await.expect("rpc connect")
}

async fn spawn_server_with_remote<TM: TaskManager + 'static>(
    tm: Arc<TM>,
    remote_url: String,
) -> ServerHarness {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let socket_path = tmp.path().join("daemon.sock");
    let listener = UnixListener::bind(&socket_path).expect("bind unix listener");
    let remote = RemoteWorkspaceProxy::from_url(&remote_url).expect("remote workspace proxy");

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let tm_for_conn = tm.clone();
            let remote_for_conn = remote.clone();
            tokio::spawn(async move {
                let _ =
                    serve_control_socket_with_remote(tm_for_conn, stream, Some(remote_for_conn))
                        .await;
            });
        }
    });

    ServerHarness {
        socket_path,
        _tmp: tmp,
    }
}

struct NoopTaskManager;

#[async_trait::async_trait]
impl TaskManager for NoopTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}

    async fn launch_task(&self, _params: TaskLaunchParams) -> TaskLaunchResult {
        TaskLaunchResult::Failure {
            error: "noop task manager".to_string(),
        }
    }

    fn task_events_receiver(
        &self,
        _task_id: &str,
    ) -> tokio::sync::broadcast::Receiver<SessionEvent> {
        let (_tx, rx) = tokio::sync::broadcast::channel(1);
        rx
    }

    async fn get_initial_tasks(&self) -> (Vec<TaskInfo>, Vec<TaskExecution>) {
        (Vec::new(), Vec::new())
    }

    async fn save_draft_task(
        &self,
        _draft_id: &str,
        _description: &str,
        _repository: &str,
        _branch: &str,
        _models: &[AgentChoice],
    ) -> SaveDraftResult {
        SaveDraftResult::Failure {
            error: "noop task manager".to_string(),
        }
    }

    async fn stop_task(&self, _task_id: &str) -> TaskStopResult {
        TaskStopResult::Failure {
            error: "noop task manager".to_string(),
        }
    }

    fn description(&self) -> &str {
        "noop task manager"
    }
}

#[derive(Clone, Default)]
struct MockRemoteWorkspaceServer {
    prepare_requests: Arc<AsyncMutex<Vec<PrepareWorkspaceRequestPayload>>>,
    cleanup_requests: Arc<AsyncMutex<Vec<CleanupWorkspaceRequestPayload>>>,
}

impl MockRemoteWorkspaceServer {
    async fn prepare_requests(&self) -> Vec<PrepareWorkspaceRequestPayload> {
        self.prepare_requests.lock().await.clone()
    }

    async fn cleanup_requests(&self) -> Vec<CleanupWorkspaceRequestPayload> {
        self.cleanup_requests.lock().await.clone()
    }
}

async fn mock_prepare_workspace(
    State(mock): State<MockRemoteWorkspaceServer>,
    Json(payload): Json<PrepareWorkspaceRequestPayload>,
) -> Json<PreparedWorkspace> {
    let task_id = payload.task_id.clone().unwrap_or_else(|| "unknown".to_string());
    mock.prepare_requests.lock().await.push(payload);
    Json(PreparedWorkspace {
        path: PathBuf::from(format!("/remote/workspaces/{task_id}")),
        snapshot_ref: Some("remote-snapshot-1".to_string()),
        cleanup_token: Some("remote-cleanup-token".to_string()),
        host_handle: HostHandle::Remote {
            executor_id: "executor-remote-1".to_string(),
            session_socket_path: PathBuf::from("/run/agent-harbor/sessions/remote-1.sock"),
        },
    })
}

async fn mock_cleanup_workspace(
    State(mock): State<MockRemoteWorkspaceServer>,
    Json(payload): Json<CleanupWorkspaceRequestPayload>,
) -> Json<()> {
    mock.cleanup_requests.lock().await.push(payload);
    Json(())
}

async fn spawn_mock_remote_server() -> (
    MockRemoteWorkspaceServer,
    String,
    tokio::task::JoinHandle<()>,
) {
    let mock = MockRemoteWorkspaceServer::default();
    let app = Router::new()
        .route("/api/v1/workspaces/prepare", post(mock_prepare_workspace))
        .route("/api/v1/workspaces/cleanup", post(mock_cleanup_workspace))
        .with_state(mock.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock remote");
    let addr = listener.local_addr().expect("mock remote addr");
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    (mock, format!("http://{addr}"), join)
}

struct TestLog {
    path: PathBuf,
    lines: Vec<String>,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "ah-daemon-workspace-{name}-{}-{nanos}.log",
            std::process::id()
        ));
        Self {
            path,
            lines: Vec::new(),
        }
    }

    fn record(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let body = self.lines.join("\n");
        let _ = std::fs::write(&self.path, body);
    }
}

/// Initialize a small test git repo at `path` with one committed file.
/// We need a real git repo because the underlying `ah agent workspace
/// prepare` (via the git provider) requires `git rev-parse --git-dir`
/// to succeed.
fn init_git_repo(path: &std::path::Path) {
    std::fs::create_dir_all(path).expect("create dir");
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(path)
            .env("GIT_AUTHOR_NAME", "ah-test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "ah-test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .reliable_output()
            .expect("git invocation");
        if !out.status.success() {
            panic!(
                "git {:?} failed: stdout={} stderr={}",
                args,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
        }
    };
    run(&["init", "--initial-branch=main"]);
    run(&["config", "user.name", "ah-test"]);
    run(&["config", "user.email", "test@example.invalid"]);
    std::fs::write(path.join("README.md"), b"hello\n").expect("write README");
    run(&["add", "."]);
    run(&["commit", "-m", "initial"]);
}

/// N4f: two parallel `prepare_workspace` calls against the same repo
/// produce two distinct local workspace paths. We use `WorkingCopyMode::Worktree`
/// with `--fs-snapshots=git` so the test doesn't depend on host-level
/// snapshot capabilities (ZFS, btrfs, AgentHarborFS) — git worktree is
/// available everywhere git is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn prepare_workspace_local_parallel_yields_distinct_paths() {
    // Initialize a temp git repo to prepare workspaces from.
    let repo_tmp = tempfile::tempdir().expect("repo tmpdir");
    let repo_path = repo_tmp.path().to_path_buf();
    init_git_repo(&repo_path);

    let (tm, _db_tmp) = fresh_task_manager().await;

    let harness = spawn_server(tm.clone()).await;
    let client = connect_client(&harness).await;

    let starting_point = StartingPoint::RepositoryBranch {
        repository: repo_path.to_string_lossy().to_string(),
        branch: "main".to_string(),
    };

    // Two parallel prepare calls with distinct task ids so the
    // daemon's underlying `ah branch create` creates
    // distinct branches/worktrees.
    let client_a = client.clone();
    let client_b = client.clone();
    let repo_a = repo_path.clone();
    let repo_b = repo_path.clone();
    let sp_a = starting_point.clone();
    let sp_b = starting_point.clone();

    let fut_a = async move {
        timeout(
            Duration::from_secs(60),
            client_a.prepare_workspace(
                repo_a,
                sp_a,
                WorkingCopyMode::Worktree,
                Some("git".to_string()),
                Some("ah-test-task-a".to_string()),
            ),
        )
        .await
        .expect("prepare_workspace A timeout")
    };

    let fut_b = async move {
        timeout(
            Duration::from_secs(60),
            client_b.prepare_workspace(
                repo_b,
                sp_b,
                WorkingCopyMode::Worktree,
                Some("git".to_string()),
                Some("ah-test-task-b".to_string()),
            ),
        )
        .await
        .expect("prepare_workspace B timeout")
    };

    let (res_a, res_b) = tokio::join!(fut_a, fut_b);
    let prepared_a = res_a.expect("prepare_workspace A returned Err");
    let prepared_b = res_b.expect("prepare_workspace B returned Err");

    // N4b: host_handle is Local for the local-mode dispatcher.
    assert_eq!(prepared_a.host_handle, HostHandle::Local);
    assert_eq!(prepared_b.host_handle, HostHandle::Local);

    // N4f: two distinct workspace paths, both existing on disk.
    assert_ne!(
        prepared_a.path, prepared_b.path,
        "parallel prepare_workspace calls must produce distinct paths"
    );
    assert!(
        prepared_a.path.exists(),
        "workspace A path does not exist: {}",
        prepared_a.path.display()
    );
    assert!(
        prepared_b.path.exists(),
        "workspace B path does not exist: {}",
        prepared_b.path.display()
    );

    // Both should have a cleanup token (git provider always produces
    // one; only InPlace / Disable yield None).
    assert!(
        prepared_a.cleanup_token.as_deref().is_some_and(|t| !t.is_empty()),
        "workspace A missing cleanup_token"
    );
    assert!(
        prepared_b.cleanup_token.as_deref().is_some_and(|t| !t.is_empty()),
        "workspace B missing cleanup_token"
    );

    // Drive cleanup_workspace through the same RPC.
    let token_a = prepared_a.cleanup_token.clone().unwrap();
    let token_b = prepared_b.cleanup_token.clone().unwrap();
    let cleanup_a = timeout(
        Duration::from_secs(30),
        client.cleanup_workspace(&token_a, &prepared_a.path),
    )
    .await
    .expect("cleanup A timeout");
    let cleanup_b = timeout(
        Duration::from_secs(30),
        client.cleanup_workspace(&token_b, &prepared_b.path),
    )
    .await
    .expect("cleanup B timeout");
    cleanup_a.expect("cleanup A failed");
    cleanup_b.expect("cleanup B failed");
}

/// N4b: prepare_workspace in `InPlace` mode short-circuits the
/// subprocess invocation (no `ah branch create` call needed)
/// and returns the repo path itself. This is a fast smoke test of the
/// daemon's request/response plumbing that doesn't depend on git, fs
/// snapshots, or any external host capability.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn prepare_workspace_inplace_returns_repo_path() {
    let repo_tmp = tempfile::tempdir().expect("repo tmpdir");
    let repo_path = repo_tmp.path().to_path_buf();

    let (tm, _db_tmp) = fresh_task_manager().await;

    let harness = spawn_server(tm.clone()).await;
    let client = connect_client(&harness).await;

    let starting_point = StartingPoint::RepositoryBranch {
        repository: repo_path.to_string_lossy().to_string(),
        branch: "main".to_string(),
    };

    let prepared = timeout(
        Duration::from_secs(10),
        client.prepare_workspace(
            repo_path.clone(),
            starting_point,
            WorkingCopyMode::InPlace,
            None,
            None,
        ),
    )
    .await
    .expect("prepare_workspace timeout")
    .expect("prepare_workspace failed");

    assert_eq!(prepared.host_handle, HostHandle::Local);
    assert_eq!(prepared.path, repo_path);
    assert_eq!(prepared.cleanup_token, None);

    // Cleanup with empty/None token is a no-op.
    let res = timeout(
        Duration::from_secs(5),
        client.cleanup_workspace("", &prepared.path),
    )
    .await
    .expect("cleanup timeout");
    res.expect("inplace cleanup failed");
}

/// N4g: when the daemon control socket is configured with a remote REST
/// workspace proxy, `PrepareWorkspace` is forwarded to the remote `ah serve`
/// contract and the daemon returns the remote host handle unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn prepare_workspace_remote_proxy_returns_remote_handle() {
    let mut log = TestLog::new("prepare_workspace_remote_proxy_returns_remote_handle");
    let (mock, remote_url, remote_join) = spawn_mock_remote_server().await;
    log.record(format!("remote_url={remote_url}"));

    let tm = Arc::new(NoopTaskManager);
    let harness = spawn_server_with_remote(tm, remote_url).await;
    let client = connect_client(&harness).await;

    let repo_path = PathBuf::from("/remote/source/repo");
    let starting_point = StartingPoint::RepositoryBranch {
        repository: repo_path.to_string_lossy().to_string(),
        branch: "main".to_string(),
    };

    let prepared = timeout(
        Duration::from_secs(10),
        client.prepare_workspace(
            repo_path.clone(),
            starting_point.clone(),
            WorkingCopyMode::Worktree,
            Some("git".to_string()),
            Some("remote-task-1".to_string()),
        ),
    )
    .await
    .unwrap_or_else(|_| {
        panic!(
            "prepare_workspace remote proxy timed out; log={}",
            log.path().display()
        )
    })
    .unwrap_or_else(|err| {
        panic!(
            "prepare_workspace remote proxy failed: {err}; log={}",
            log.path().display()
        )
    });

    log.record(format!("prepared={prepared:?}"));

    assert_eq!(
        prepared.path,
        PathBuf::from("/remote/workspaces/remote-task-1")
    );
    assert_eq!(prepared.snapshot_ref.as_deref(), Some("remote-snapshot-1"));
    assert_eq!(
        prepared.cleanup_token.as_deref(),
        Some("remote-cleanup-token")
    );
    match &prepared.host_handle {
        HostHandle::Remote {
            executor_id,
            session_socket_path,
        } => {
            assert_eq!(executor_id, "executor-remote-1");
            assert_eq!(
                session_socket_path,
                &PathBuf::from("/run/agent-harbor/sessions/remote-1.sock")
            );
        }
        HostHandle::Local => panic!(
            "remote proxy must reject/avoid local host handles; log={}",
            log.path().display()
        ),
    }

    let requests = mock.prepare_requests().await;
    log.record(format!("prepare_requests={requests:?}"));
    assert_eq!(
        requests.len(),
        1,
        "mock should receive exactly one prepare request; log={}",
        log.path().display()
    );
    assert_eq!(requests[0].repo_path, repo_path);
    assert_eq!(requests[0].starting_point, starting_point);
    assert_eq!(requests[0].working_copy_mode, WorkingCopyMode::Worktree);
    assert_eq!(requests[0].fs_snapshots.as_deref(), Some("git"));
    assert_eq!(requests[0].task_id.as_deref(), Some("remote-task-1"));

    timeout(
        Duration::from_secs(10),
        client.cleanup_workspace(
            prepared.cleanup_token.as_deref().expect("cleanup token"),
            &prepared.path,
        ),
    )
    .await
    .unwrap_or_else(|_| {
        panic!(
            "cleanup_workspace remote proxy timed out; log={}",
            log.path().display()
        )
    })
    .unwrap_or_else(|err| {
        panic!(
            "cleanup_workspace remote proxy failed: {err}; log={}",
            log.path().display()
        )
    });

    let cleanup_requests = mock.cleanup_requests().await;
    log.record(format!("cleanup_requests={cleanup_requests:?}"));
    assert_eq!(
        cleanup_requests.len(),
        1,
        "mock should receive exactly one cleanup request; log={}",
        log.path().display()
    );
    assert_eq!(cleanup_requests[0].cleanup_token, "remote-cleanup-token");
    assert_eq!(cleanup_requests[0].exec_path, prepared.path);

    remote_join.abort();
}
