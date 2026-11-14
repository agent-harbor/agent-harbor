// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)]

//! E2E test: REST server starting point workflow (M52).
//!
//! Verifies the complete starting point lifecycle through the REST API:
//! create, list, get by ID, delete, and task creation with `from_snapshot`.
//! Uses a `HostFsStartingPointProvider` backed by a `GitProvider` with a
//! real temporary Git repository, exercising the full filesystem path.
//!
//! # Test coverage
//!
//! - `POST /api/v1/starting-points` -- create clean-clone and clean-build starting points
//! - `GET /api/v1/starting-points` -- list all or filter by `?repo_url=`
//! - `GET /api/v1/starting-points/:id` -- fetch a specific starting point
//! - `DELETE /api/v1/starting-points/:id` -- delete a starting point
//! - `POST /api/v1/tasks` with `from_snapshot` -- create tasks referencing starting points
//! - Error cases: invalid kind, missing provider (501), not-found IDs
//!
//! # Execution context
//!
//! Full REST server with `HostFsStartingPointProvider` + `GitProvider` backed
//! by a real temporary Git repository. The only mock is the simulated build
//! command (e.g. `echo built > build-output.txt`).

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_fs_snapshots::GitProvider;
use ah_rest_server::mock_dependencies::MockServerDependencies;
use ah_rest_server::{DeploymentMode, Server, ServerConfig};
use ah_starting_point::{HostFsStartingPointProvider, StartingPointProvider};
use reqwest::Client;
use serde_json::Value;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Test infrastructure
// ---------------------------------------------------------------------------

/// Per-test log file that prints its path on failure (panics).
/// This keeps console output small while retaining full fidelity in files.
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "ah-rest-server-{}-{}.log",
            name,
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("create test log file");
        Self { path, file }
    }

    fn record(&mut self, msg: &str) {
        use std::io::Write;
        writeln!(self.file, "{}", msg).expect("write test log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Ok(meta) = std::fs::metadata(&self.path) {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    meta.len()
                );
            } else {
                eprintln!("test log available at {}", self.path.display());
            }
        }
    }
}

/// Run a git command in the given directory, panicking on failure.
/// Used to set up the temporary test repository.
fn run_git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .reliable_output()
        .expect("git command failed to execute");
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Create a temporary Git repository with tracked files and an initial commit.
///
/// Returns `(TempDir, commit_hash)`. The repo contains:
/// - `README.md`
/// - `src.txt`
/// - `src/main.rs`
///
/// Git config is set to avoid GPG signing (which would fail in CI/sandbox
/// environments where a signing key may be configured globally but requires
/// TTY interaction).
fn create_test_repo() -> (TempDir, String) {
    let dir = TempDir::new().expect("create temp dir");
    let repo = dir.path();

    // Initialise the repository.
    run_git(repo, &["init"]);
    run_git(repo, &["config", "user.email", "test@test.com"]);
    run_git(repo, &["config", "user.name", "Test"]);
    // Disable GPG signing to avoid failures in CI and developer environments
    // where a signing key may be configured globally but requires TTY interaction.
    run_git(repo, &["config", "commit.gpgSign", "false"]);

    // Create tracked files that the starting point provider will snapshot.
    std::fs::write(repo.join("README.md"), "# E2E Test Repo\n").unwrap();
    std::fs::write(repo.join("src.txt"), "source code\n").unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();

    // Commit all tracked files.
    run_git(repo, &["add", "."]);
    run_git(repo, &["commit", "-m", "initial commit"]);

    // Obtain the commit hash via `git rev-parse HEAD`.
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .reliable_output()
        .expect("git rev-parse");
    let commit = String::from_utf8(output.stdout).unwrap().trim().to_string();

    (dir, commit)
}

/// Create a `GitProvider` configured to use temp directories for shadows
/// and worktrees, avoiding interference with the user's real cache.
fn create_git_provider(temp_base: &Path) -> GitProvider {
    GitProvider::with_config(
        temp_base.join("shadows"),
        temp_base.join("worktrees"),
        false, // don't include untracked files in snapshots
    )
}

/// Output from `spawn_server_with_starting_points`, bundling all the pieces
/// that the test needs: the server URL, the background task handle, the
/// repository URL (local path), the commit hash, and the temp directories
/// (kept alive so that the filesystem resources are not dropped mid-test).
struct TestServer {
    base_url: String,
    server_handle: tokio::task::JoinHandle<()>,
    repo_url: String,
    commit: String,
    /// Keep the temp dirs alive for the lifetime of the test.
    _repo_dir: TempDir,
    _work_dir: TempDir,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.server_handle.abort();
    }
}

/// Spawn a test REST server with a `HostFsStartingPointProvider` backed by a
/// `GitProvider` and a real temporary Git repository.
///
/// This sets up the full filesystem path that the M52 spec requires: REST
/// server + real filesystem (no in-memory mock). The only thing that is
/// simulated in the test is the build command string passed in the request
/// body (e.g. `echo built > build-output.txt`).
async fn spawn_server_with_starting_points() -> TestServer {
    // Create the temporary Git repository with tracked files and a commit.
    let (repo_dir, commit) = create_test_repo();
    let repo_url = repo_dir.path().to_str().unwrap().to_string();

    // Create a separate temp directory for the GitProvider's shadow repos
    // and worktrees, keeping them isolated from the source repository.
    let work_dir = TempDir::new().expect("create work dir for GitProvider");
    let git_provider = create_git_provider(work_dir.path());

    // Build the HostFsStartingPointProvider from the GitProvider. This is
    // the Layer 2 provider that the REST handlers interact with.
    let provider = Arc::new(HostFsStartingPointProvider::new(Box::new(git_provider)));

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("parse loopback bind address"),
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..ServerConfig::default()
    };

    // Build mock dependencies (database, session store, task controller) and
    // inject the real starting point provider into AppState.
    let deps = MockServerDependencies::new(config.clone())
        .await
        .expect("create mock dependencies");
    let mut state = deps.into_state();
    state.starting_point_provider = Some(Arc::clone(&provider) as Arc<dyn StartingPointProvider>);

    let server = Server::with_state(config, state).await.expect("create server");

    // Keep ownership of the kernel-assigned port from allocation through
    // serving. Releasing a probe listener here would allow another parallel
    // test or process to claim the port before `Server::run` binds it.
    let bound = server.bind().await.expect("bind server");
    let base_url = format!("http://{}", bound.local_addr());

    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server run");
    });

    wait_for_health(&base_url).await;

    TestServer {
        base_url,
        server_handle: handle,
        repo_url,
        commit,
        _repo_dir: repo_dir,
        _work_dir: work_dir,
    }
}

/// Poll the health endpoint until it responds 200 or a timeout expires.
async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(resp) = client.get(&healthz).send().await {
            if resp.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ---------------------------------------------------------------------------
// E2E Test
// ---------------------------------------------------------------------------

/// Complete REST server starting point workflow.
///
/// Exercises the full CRUD lifecycle plus task creation with `from_snapshot`:
///
/// 1. Create a clean-clone starting point via POST
/// 2. List starting points via GET -- verify the new one appears
/// 3. Get by ID -- verify response details
/// 4. Create a clean-build starting point with a simulated build command
/// 5. List again (unfiltered) -- verify both appear
/// 6. List with `?repo_url=` filter -- verify filtering works
/// 7. Delete the clean-clone starting point
/// 8. List again -- verify only the clean-build remains
/// 9. Error cases: get deleted ID, invalid kind, dirty kind
/// 10. Create a task with `from_snapshot` set to the clean-build starting point ID
/// 11. Create a task with `from_snapshot` set to the string "clean"
/// 12. Create a task with `from_snapshot` set to a non-existent ID (should still succeed)
///
/// **Execution context:** full REST server with `HostFsStartingPointProvider` +
/// `GitProvider` backed by a real temporary Git repository; only the build
/// command is simulated.
#[tokio::test]
async fn e2e_starting_points_rest_workflow() {
    let mut log = TestLog::new("e2e_starting_points_rest_workflow");
    log.record("Starting atomically bound REST server");

    let server = spawn_server_with_starting_points().await;
    let base_url = &server.base_url;
    let repo_url = &server.repo_url;
    let commit = &server.commit;

    let client = Client::new();
    let api = format!("{}/api/v1/starting-points", base_url);
    // RepoConfig.url is `Option<url::Url>`, so bare paths like "/tmp/xxx"
    // are not valid -- they need the `file://` scheme prefix.
    let repo_file_url = format!("file://{}", repo_url);

    // -----------------------------------------------------------------------
    // Step 1: Create a clean-clone starting point
    // -----------------------------------------------------------------------
    log.record("Step 1: POST clean-clone starting point");

    let create_resp = client
        .post(&api)
        .json(&serde_json::json!({
            "repo_url": repo_url,
            "commit": commit,
            "kind": "clean-clone"
        }))
        .send()
        .await
        .expect("POST clean-clone");

    assert_eq!(
        create_resp.status().as_u16(),
        200,
        "POST clean-clone should succeed"
    );
    let sp1: Value = create_resp.json().await.expect("parse clean-clone response");
    log.record(&format!("Created clean-clone: {}", sp1));

    let sp1_id = sp1["id"].as_str().expect("clean-clone should have id");
    assert_eq!(sp1["kind"].as_str().unwrap(), "clean-clone");
    assert_eq!(sp1["repo_url"].as_str().unwrap(), repo_url);
    assert_eq!(sp1["base_commit"].as_str().unwrap(), commit.as_str());
    assert_eq!(
        sp1["artifact"]["kind"].as_str().unwrap(),
        "filesystem-snapshot"
    );
    assert_eq!(
        sp1["artifact"]["resolved_source_commit"].as_str().unwrap(),
        commit.as_str()
    );
    assert_eq!(
        sp1["artifact"]["provider_native_artifact_ref"]["provider"].as_str().unwrap(),
        "git"
    );
    assert_eq!(
        sp1["artifact"]["retention_class"].as_str().unwrap(),
        "cache"
    );
    assert!(
        sp1["created_at"].as_str().is_some(),
        "should have created_at timestamp"
    );

    // -----------------------------------------------------------------------
    // Step 2: List starting points -- verify the new one appears
    // -----------------------------------------------------------------------
    log.record("Step 2: GET list starting points");

    let list_resp = client.get(&api).send().await.expect("GET list starting points");
    assert_eq!(list_resp.status().as_u16(), 200);
    let list_body: Value = list_resp.json().await.expect("parse list response");
    log.record(&format!("List response: {}", list_body));

    assert_eq!(
        list_body["count"].as_u64().unwrap(),
        1,
        "should have exactly 1 starting point after creating clean-clone"
    );
    assert_eq!(
        list_body["starting_points"][0]["id"].as_str().unwrap(),
        sp1_id
    );
    assert_eq!(
        list_body["starting_points"][0]["artifact"]["kind"].as_str().unwrap(),
        "filesystem-snapshot"
    );

    // -----------------------------------------------------------------------
    // Step 3: Get by ID -- verify response details
    // -----------------------------------------------------------------------
    log.record("Step 3: GET starting point by ID");

    let get_resp = client.get(format!("{}/{}", api, sp1_id)).send().await.expect("GET by ID");
    assert_eq!(get_resp.status().as_u16(), 200);
    let get_body: Value = get_resp.json().await.expect("parse get-by-id response");
    log.record(&format!("Get by ID response: {}", get_body));

    assert_eq!(get_body["id"].as_str().unwrap(), sp1_id);
    assert_eq!(get_body["kind"].as_str().unwrap(), "clean-clone");
    assert_eq!(get_body["repo_url"].as_str().unwrap(), repo_url);
    assert_eq!(
        get_body["artifact"]["architecture"]["arch"].as_str().unwrap(),
        std::env::consts::ARCH
    );

    // -----------------------------------------------------------------------
    // Step 4: Create a clean-build starting point with a simulated build command
    // -----------------------------------------------------------------------
    log.record("Step 4: POST clean-build starting point");

    let create_build_resp = client
        .post(&api)
        .json(&serde_json::json!({
            "repo_url": repo_url,
            "commit": commit,
            "build_command": "echo built > build-output.txt",
            "kind": "clean-build"
        }))
        .send()
        .await
        .expect("POST clean-build");

    assert_eq!(
        create_build_resp.status().as_u16(),
        200,
        "POST clean-build should succeed"
    );
    let sp2: Value = create_build_resp.json().await.expect("parse clean-build response");
    log.record(&format!("Created clean-build: {}", sp2));

    let sp2_id = sp2["id"].as_str().expect("clean-build should have id");
    assert_eq!(sp2["kind"].as_str().unwrap(), "clean-build");
    assert_eq!(sp2["base_commit"].as_str().unwrap(), commit.as_str());
    assert_eq!(
        sp2["artifact"]["kind"].as_str().unwrap(),
        "filesystem-snapshot"
    );
    assert_eq!(
        sp2["artifact"]["build_duration"].as_u64().unwrap(),
        sp2["creation_duration_ms"].as_u64().unwrap()
    );

    // -----------------------------------------------------------------------
    // Step 5: List all starting points -- verify both appear
    // -----------------------------------------------------------------------
    log.record("Step 5: GET list all starting points");

    let list_all_resp = client.get(&api).send().await.expect("GET list all");
    assert_eq!(list_all_resp.status().as_u16(), 200);
    let list_all: Value = list_all_resp.json().await.expect("parse list-all response");
    log.record(&format!("List all response: {}", list_all));

    assert_eq!(
        list_all["count"].as_u64().unwrap(),
        2,
        "should have 2 starting points"
    );
    let ids: Vec<&str> = list_all["starting_points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sp| sp["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&sp1_id), "list should contain clean-clone ID");
    assert!(ids.contains(&sp2_id), "list should contain clean-build ID");

    // -----------------------------------------------------------------------
    // Step 6: List with repo_url filter
    // -----------------------------------------------------------------------
    log.record("Step 6: GET list with repo_url filter");

    let filtered_resp = client
        .get(format!("{}?repo_url={}", api, repo_url))
        .send()
        .await
        .expect("GET filtered list");
    assert_eq!(filtered_resp.status().as_u16(), 200);
    let filtered: Value = filtered_resp.json().await.expect("parse filtered response");
    assert_eq!(
        filtered["count"].as_u64().unwrap(),
        2,
        "filter by same repo_url should return both"
    );

    // Filter by a non-existent repo -- should return zero results.
    let empty_resp = client
        .get(format!(
            "{}?repo_url={}",
            api, "https://github.com/other/repo"
        ))
        .send()
        .await
        .expect("GET filtered empty list");
    assert_eq!(empty_resp.status().as_u16(), 200);
    let empty: Value = empty_resp.json().await.expect("parse empty response");
    assert_eq!(
        empty["count"].as_u64().unwrap(),
        0,
        "filter by unknown repo_url should return 0"
    );

    // -----------------------------------------------------------------------
    // Step 7: Delete the clean-clone starting point
    // -----------------------------------------------------------------------
    log.record("Step 7: DELETE clean-clone starting point");

    let delete_resp = client
        .delete(format!("{}/{}", api, sp1_id))
        .send()
        .await
        .expect("DELETE clean-clone");
    assert_eq!(delete_resp.status().as_u16(), 200, "DELETE should succeed");
    let delete_body: Value = delete_resp.json().await.expect("parse delete response");
    assert_eq!(
        delete_body["deleted"].as_str().unwrap(),
        sp1_id,
        "delete response should echo the deleted ID"
    );

    // -----------------------------------------------------------------------
    // Step 8: List again -- verify only the clean-build remains
    // -----------------------------------------------------------------------
    log.record("Step 8: GET list after deletion");

    let list_after_delete = client.get(&api).send().await.expect("GET list after delete");
    assert_eq!(list_after_delete.status().as_u16(), 200);
    let list_after: Value = list_after_delete.json().await.expect("parse list after delete");
    log.record(&format!("List after delete: {}", list_after));

    assert_eq!(
        list_after["count"].as_u64().unwrap(),
        1,
        "should have exactly 1 starting point after deleting clean-clone"
    );
    assert_eq!(
        list_after["starting_points"][0]["id"].as_str().unwrap(),
        sp2_id,
        "remaining starting point should be the clean-build"
    );

    // -----------------------------------------------------------------------
    // Step 9: Error cases
    // -----------------------------------------------------------------------
    log.record("Step 9: Error cases");

    // 9a: GET deleted ID should return an error.
    let get_deleted =
        client.get(format!("{}/{}", api, sp1_id)).send().await.expect("GET deleted ID");
    assert!(
        get_deleted.status().is_client_error() || get_deleted.status().is_server_error(),
        "GET deleted ID should fail (got {})",
        get_deleted.status()
    );

    // 9b: Invalid kind should return 400.
    let bad_kind = client
        .post(&api)
        .json(&serde_json::json!({
            "repo_url": repo_url,
            "commit": commit,
            "kind": "invalid-kind"
        }))
        .send()
        .await
        .expect("POST invalid kind");
    assert_eq!(
        bad_kind.status().as_u16(),
        400,
        "invalid kind should return 400"
    );

    // 9c: Dirty kind should return 400 (not yet supported via REST).
    let dirty = client
        .post(&api)
        .json(&serde_json::json!({
            "repo_url": repo_url,
            "kind": "dirty"
        }))
        .send()
        .await
        .expect("POST dirty");
    assert_eq!(dirty.status().as_u16(), 400, "dirty kind should return 400");

    // 9d: DELETE non-existent ID should return an error.
    let delete_nonexistent = client
        .delete(format!("{}/nonexistent-id-999", api))
        .send()
        .await
        .expect("DELETE nonexistent");
    assert!(
        delete_nonexistent.status().is_client_error()
            || delete_nonexistent.status().is_server_error(),
        "DELETE nonexistent should fail (got {})",
        delete_nonexistent.status()
    );

    // -----------------------------------------------------------------------
    // Step 10: Create a task with `from_snapshot` set to the clean-build SP ID
    //
    // This verifies the M52 deliverable "test creates task with starting point
    // selection". The task creation endpoint accepts `from_snapshot` and
    // returns session IDs; workspace provisioning happens asynchronously.
    // -----------------------------------------------------------------------
    log.record("Step 10: POST task with from_snapshot = sp2_id");

    let task_api = format!("{}/api/v1/tasks", base_url);

    let task_resp = client
        .post(&task_api)
        .json(&serde_json::json!({
            "prompt": "Test task with starting point",
            "repo": {
                "mode": "git",
                "url": repo_file_url,
                "branch": "main"
            },
            "runtime": {
                "type": "local"
            },
            "agents": [{
                "agent": {
                    "software": "Claude",
                    "version": "latest"
                },
                "model": "sonnet",
                "count": 1,
                "settings": {},
                "display_name": "test-agent"
            }],
            "output": {
                "format": "text",
                "flavor": "native"
            },
            "fromSnapshot": sp2_id
        }))
        .send()
        .await
        .expect("POST task with from_snapshot");

    log.record(&format!(
        "Task creation response status: {}",
        task_resp.status()
    ));
    assert_eq!(
        task_resp.status().as_u16(),
        201,
        "task creation with from_snapshot should succeed (HTTP 201 Created)"
    );

    let task_body: Value = task_resp.json().await.expect("parse task creation response");
    log.record(&format!("Task response body: {}", task_body));

    // Verify the response contains session_ids (non-empty array).
    let session_ids = task_body["session_ids"]
        .as_array()
        .expect("task response should have session_ids array");
    assert!(
        !session_ids.is_empty(),
        "task response should have at least one session ID"
    );

    // Verify the response contains a status field.
    assert!(
        task_body["status"].as_str().is_some(),
        "task response should have a status field"
    );

    // -----------------------------------------------------------------------
    // Step 11: Create a task with `from_snapshot` = "clean"
    //
    // This verifies that task creation accepts well-known snapshot alias
    // strings in addition to specific starting point IDs. The server
    // treats `from_snapshot` as informational at this layer -- workspace
    // provisioning is asynchronous.
    // -----------------------------------------------------------------------
    log.record("Step 11: POST task with from_snapshot = \"clean\"");

    let task_resp_clean = client
        .post(&task_api)
        .json(&serde_json::json!({
            "prompt": "Test task with clean starting point alias",
            "repo": {
                "mode": "git",
                "url": repo_file_url,
                "branch": "main"
            },
            "runtime": {
                "type": "local"
            },
            "agents": [{
                "agent": {
                    "software": "Claude",
                    "version": "latest"
                },
                "model": "sonnet",
                "count": 1,
                "settings": {},
                "display_name": "test-agent"
            }],
            "output": {
                "format": "text",
                "flavor": "native"
            },
            "fromSnapshot": "clean"
        }))
        .send()
        .await
        .expect("POST task with from_snapshot=clean");

    log.record(&format!(
        "Task creation (clean) response status: {}",
        task_resp_clean.status()
    ));
    assert_eq!(
        task_resp_clean.status().as_u16(),
        201,
        "task creation with from_snapshot='clean' should succeed (HTTP 201 Created)"
    );

    let task_body_clean: Value =
        task_resp_clean.json().await.expect("parse task creation response (clean)");
    let session_ids_clean = task_body_clean["session_ids"]
        .as_array()
        .expect("task response (clean) should have session_ids");
    assert!(
        !session_ids_clean.is_empty(),
        "task response (clean) should have at least one session ID"
    );

    // -----------------------------------------------------------------------
    // Step 12: Create a task with `from_snapshot` = non-existent ID
    //
    // Verifies that `from_snapshot` is treated as informational at the REST
    // layer -- the task creation succeeds even if the referenced starting
    // point does not exist. Actual workspace provisioning (which would fail)
    // happens asynchronously in the task executor, not in the REST handler.
    // -----------------------------------------------------------------------
    log.record("Step 12: POST task with from_snapshot = non-existent ID");

    let task_resp_nonexistent = client
        .post(&task_api)
        .json(&serde_json::json!({
            "prompt": "Test task with non-existent starting point",
            "repo": {
                "mode": "git",
                "url": repo_file_url,
                "branch": "main"
            },
            "runtime": {
                "type": "local"
            },
            "agents": [{
                "agent": {
                    "software": "Claude",
                    "version": "latest"
                },
                "model": "sonnet",
                "count": 1,
                "settings": {},
                "display_name": "test-agent"
            }],
            "output": {
                "format": "text",
                "flavor": "native"
            },
            "fromSnapshot": "sp-does-not-exist-12345"
        }))
        .send()
        .await
        .expect("POST task with from_snapshot=nonexistent");

    log.record(&format!(
        "Task creation (nonexistent) response status: {}",
        task_resp_nonexistent.status()
    ));
    assert_eq!(
        task_resp_nonexistent.status().as_u16(),
        201,
        "task creation with non-existent from_snapshot should succeed (informational field)"
    );

    let task_body_nonexistent: Value = task_resp_nonexistent
        .json()
        .await
        .expect("parse task creation response (nonexistent)");
    let session_ids_nonexistent = task_body_nonexistent["session_ids"]
        .as_array()
        .expect("task response (nonexistent) should have session_ids");
    assert!(
        !session_ids_nonexistent.is_empty(),
        "task response (nonexistent) should have at least one session ID"
    );

    log.record("All steps passed.");
}

/// Serve a REST server with no `starting-point.tracked-refs`, optionally with
/// the branch-maintenance service a real `ah server start` always has.
async fn spawn_server_without_tracked_refs(
    with_service: bool,
) -> (String, tokio::task::JoinHandle<()>) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("parse loopback bind address"),
        deployment_mode: DeploymentMode::SingleUser,
        ..ServerConfig::default()
    };
    let deps = MockServerDependencies::new(config.clone())
        .await
        .expect("create mock dependencies");
    let mut state = deps.into_state();
    state.branch_maintenance_service =
        with_service.then(ah_rest_server::state::default_branch_maintenance_service);
    state.branch_maintenance_tracked_refs = Arc::new(Vec::new());
    let server = Server::with_state(config, state).await.expect("create server");
    let bound = server.bind().await.expect("bind server");
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server run");
    });
    wait_for_health(&base_url).await;
    (base_url, handle)
}

/// `GET /api/v1/starting-points/branch-maintenance/status` on a server that
/// tracks no refs is the ordinary state of every hub that never configured
/// branch maintenance; the WebUI reads it on every task-details load. It
/// answers `200` with an empty status, never a 4xx/5xx.
#[tokio::test]
async fn e2e_branch_maintenance_status_unconfigured_is_empty_200() {
    let mut log = TestLog::new("e2e_branch_maintenance_status_unconfigured_is_empty_200");
    for with_service in [true, false] {
        let (base_url, handle) = spawn_server_without_tracked_refs(with_service).await;
        let resp = Client::new()
            .get(format!(
                "{base_url}/api/v1/starting-points/branch-maintenance/status"
            ))
            .send()
            .await
            .expect("GET branch-maintenance status");
        let status = resp.status().as_u16();
        let body = resp.text().await.expect("read status body");
        log.record(&format!("with_service={with_service}: {status} {body}"));
        handle.abort();
        assert_eq!(
            status, 200,
            "unconfigured branch maintenance (service={with_service}) must answer 200, got \
             {status}: {body}"
        );
        let body: Value = serde_json::from_str(&body).expect("status body is JSON");
        assert_eq!(body["configuredTrackedRefs"], serde_json::json!([]));
        assert_eq!(body["statuses"], serde_json::json!([]));
        assert_eq!(body["count"], 0);
    }
}
