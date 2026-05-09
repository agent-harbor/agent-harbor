// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M13d (N4f): integration test for the daemon's `PrepareWorkspace` RPC
//! in local mode.
//!
//! Spins up an in-process daemon hooked to `GenericLocalTaskManager`,
//! drives `prepare_workspace` for a temp git repo with two parallel
//! tasks, and asserts that both calls return distinct workspace paths
//! that exist on disk. The test exercises the full
//! `RpcTaskManager::prepare_workspace` → `serve_control_socket` →
//! `prepare_workspace_local` → `ah agent workspace prepare` chain.
//!
//! Acceptance:
//! - N4a: PrepareWorkspace RPC payload round-trips and the daemon
//!   dispatches it.
//! - N4b: local-mode dispatcher reuses the existing `ah agent workspace
//!   prepare` flow (which wraps `prepare_workspace_with_fallback`) and
//!   returns `host_handle = Local`.
//! - N4f: two parallel calls produce two distinct workspace paths.

#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_core::local_task_manager::GenericLocalTaskManager;
use ah_core::task_manager::{StartingPoint, TaskManager};
use ah_core::workspace_prep::HostHandle;
use ah_core::{AgentExecutionConfig, WorkingCopyMode};
use ah_daemon::rpc::client::RpcTaskManager;
use ah_daemon::rpc::server::serve_control_socket;
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;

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
            .output()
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
/// snapshot capabilities (ZFS, btrfs, AgentFS) — git worktree is
/// available everywhere git is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn prepare_workspace_local_parallel_yields_distinct_paths() {
    // Initialize a temp git repo to prepare workspaces from.
    let repo_tmp = tempfile::tempdir().expect("repo tmpdir");
    let repo_path = repo_tmp.path().to_path_buf();
    init_git_repo(&repo_path);

    let tm = GenericLocalTaskManager::new(
        AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        },
        None,
    )
    .await
    .expect("create LocalTaskManager");
    let tm = Arc::new(tm);

    let harness = spawn_server(tm.clone()).await;
    let client = connect_client(&harness).await;

    let starting_point = StartingPoint::RepositoryBranch {
        repository: repo_path.to_string_lossy().to_string(),
        branch: "main".to_string(),
    };

    // Two parallel prepare calls with distinct task ids so the
    // daemon's underlying `ah agent workspace prepare` creates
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
/// subprocess invocation (no `ah agent workspace prepare` call needed)
/// and returns the repo path itself. This is a fast smoke test of the
/// daemon's request/response plumbing that doesn't depend on git, fs
/// snapshots, or any external host capability.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn prepare_workspace_inplace_returns_repo_path() {
    let repo_tmp = tempfile::tempdir().expect("repo tmpdir");
    let repo_path = repo_tmp.path().to_path_buf();

    let tm = GenericLocalTaskManager::new(
        AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        },
        None,
    )
    .await
    .expect("create LocalTaskManager");
    let tm = Arc::new(tm);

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
