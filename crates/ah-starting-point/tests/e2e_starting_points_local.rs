// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end integration tests for the local-mode starting point workflow.
//!
//! These tests exercise the full Layer 2 -> Layer 1 path using real temp git
//! repositories and the `GitProvider` backend, which is available everywhere
//! (no ZFS/Btrfs/AgentHarborFS infrastructure required).
//!
//! # Test matrix
//!
//! | Test                                       | What it verifies                                       |
//! |--------------------------------------------|--------------------------------------------------------|
//! | `e2e_starting_points_local_workflow`        | Full lifecycle: create, get, build, prepare, isolate, delete |
//! | `e2e_multi_agent_starting_point_sharing`    | Multiple workspaces from same SP share build artifacts, but are isolated |
//! | `e2e_concurrent_starting_point_access`      | Concurrent `prepare_workspace` calls don't corrupt state |
//!
//! # Running
//!
//! ```text
//! cargo test -p ah-starting-point --test e2e_starting_points_local
//! ```

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

use ah_domain_types::fs_snapshots::WorkingCopyMode;
use ah_domain_types::starting_point::{BuildConfig, StartingPointKind};
use ah_fs_snapshots::GitProvider;
use ah_starting_point::{HostFsStartingPointProvider, StartingPointProvider};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Create a temp git repo with initial tracked files and return the
/// (`TempDir`, commit_hash) pair.
///
/// The repo contains:
/// - `README.md`
/// - `src.txt`
/// - `src/main.rs`
/// - `Makefile` (a simple script target for build simulation)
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

    // Create tracked files.
    std::fs::write(repo.join("README.md"), "# E2E Test Repo\n").unwrap();
    std::fs::write(repo.join("src.txt"), "source code\n").unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
    // A simple Makefile-like script that can be invoked by the build command.
    std::fs::write(repo.join("Makefile"), "all:\n\techo built\n").unwrap();

    // Commit.
    run_git(repo, &["add", "."]);
    run_git(repo, &["commit", "-m", "initial commit"]);

    // Get the commit hash.
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .reliable_output()
        .expect("git rev-parse");
    let commit = String::from_utf8(output.stdout).unwrap().trim().to_string();

    (dir, commit)
}

/// Run a git command in the given directory, panicking on failure.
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

/// Create a `GitProvider` configured to use temp directories for shadows
/// and worktrees, avoiding interference with the user's real cache.
fn create_git_provider(temp_base: &Path) -> GitProvider {
    GitProvider::with_config(
        temp_base.join("shadows"),
        temp_base.join("worktrees"),
        false, // don't include untracked files in snapshots
    )
}

/// Create a `HostFsStartingPointProvider` backed by a `GitProvider` rooted
/// in the given temporary directory.
fn create_provider(temp_base: &Path) -> HostFsStartingPointProvider {
    let git = create_git_provider(temp_base);
    HostFsStartingPointProvider::new(Box::new(git))
}

/// Split an append-per-execution tally file into its recorded entries.
///
/// Blank lines and trailing whitespace are dropped so the result is
/// independent of the interpreter's line ending (`\n` from `sh`, `\r\n` from
/// `cmd.exe`) and of whether it emitted a trailing newline.
fn tally_lines(contents: &str) -> Vec<&str> {
    contents.lines().map(str::trim).filter(|line| !line.is_empty()).collect()
}

/// Set up the per-test log file according to the project convention.
///
/// Returns the path to the log file. On success the caller should print
/// minimal output; on failure the test runner surfaces the log file path.
fn setup_test_log(test_name: &str) -> std::path::PathBuf {
    let log_dir = std::env::temp_dir().join("ah-e2e-test-logs");
    std::fs::create_dir_all(&log_dir).expect("create log directory");

    let log_file = log_dir.join(format!("{test_name}.log"));
    // Truncate any previous log for this test.
    std::fs::write(&log_file, "").expect("truncate log file");
    log_file
}

/// Write a message to the test log file.
fn log_to_file(log_path: &Path, msg: &str) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(log_path)
        .expect("open log file for append");
    writeln!(f, "{msg}").expect("write to log file");
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Complete local mode starting point workflow.
///
/// Exercises the full lifecycle:
/// 1. Create a clean-clone starting point from a real git repo.
/// 2. Verify the starting point is retrievable via `get()`.
/// 3. Create a clean-build starting point with a simulated build command.
/// 4. Prepare a workspace from the clean-build starting point.
/// 5. Verify the workspace has both source files and build output.
/// 6. Simulate agent work by modifying a file in the workspace.
/// 7. Verify the original starting point snapshot is NOT modified (isolation).
/// 8. Delete the starting point and verify it is gone.
///
/// **e2e**: full CLI-equivalent path through real filesystem + real git.
/// **mocks**: simulated build command (`echo "built" > build-output.txt`).
#[tokio::test]
async fn e2e_starting_points_local_workflow() {
    let log_path = setup_test_log("e2e_starting_points_local_workflow");
    log_to_file(&log_path, "=== e2e_starting_points_local_workflow ===");

    // -- Setup --
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());
    let repo_url = repo_dir.path().to_str().unwrap();

    log_to_file(&log_path, &format!("repo_url={repo_url}, commit={commit}"));

    // Step 1: Create a clean-clone starting point.
    log_to_file(&log_path, "Step 1: creating clean clone");
    let clone_sp = provider
        .create_clean_clone(repo_url, &commit)
        .await
        .expect("create_clean_clone should succeed");
    assert_eq!(clone_sp.kind, StartingPointKind::CleanClone);
    assert_eq!(clone_sp.base_commit, commit);

    // Step 2: Verify the starting point is retrievable via get().
    log_to_file(&log_path, "Step 2: verifying get()");
    let fetched = provider.get(&clone_sp.id).await.expect("get should find the clean clone");
    assert_eq!(fetched.id, clone_sp.id);
    assert_eq!(fetched.kind, StartingPointKind::CleanClone);

    // Step 3: Create a clean-build starting point with a simulated build command.
    log_to_file(&log_path, "Step 3: creating clean build");
    let build_config = BuildConfig {
        build_command: "echo built > build-output.txt".to_string(),
        env: Default::default(),
        timeout: None,
    };
    let build_sp = provider
        .create_clean_build(repo_url, &commit, &build_config)
        .await
        .expect("create_clean_build should succeed");
    assert_eq!(build_sp.kind, StartingPointKind::CleanBuild);
    assert_eq!(build_sp.base_commit, commit);

    // Step 4: Prepare a workspace from the clean-build starting point.
    log_to_file(&log_path, "Step 4: preparing workspace from clean build");
    let workspace = provider
        .prepare_workspace(&build_sp, WorkingCopyMode::Worktree)
        .await
        .expect("prepare_workspace should succeed");

    assert!(
        workspace.exec_path.exists(),
        "workspace directory should exist on disk"
    );

    // Step 5: Verify the workspace has source files and build output.
    log_to_file(&log_path, "Step 5: verifying workspace contents");
    assert!(
        workspace.exec_path.join("README.md").exists(),
        "tracked file README.md should exist in workspace"
    );
    assert!(
        workspace.exec_path.join("src.txt").exists(),
        "tracked file src.txt should exist in workspace"
    );
    assert!(
        workspace.exec_path.join("src/main.rs").exists(),
        "tracked file src/main.rs should exist in workspace"
    );
    assert!(
        workspace.exec_path.join("build-output.txt").exists(),
        "build output file should exist in workspace"
    );
    let build_output = std::fs::read_to_string(workspace.exec_path.join("build-output.txt"))
        .expect("read build output");
    assert!(
        build_output.trim() == "built",
        "build output should contain 'built', got: {build_output:?}"
    );

    // Step 6: Simulate agent work by modifying a file in the workspace.
    log_to_file(&log_path, "Step 6: simulating agent work");
    let agent_marker = "agent-was-here";
    std::fs::write(workspace.exec_path.join("agent-output.txt"), agent_marker)
        .expect("write agent output to workspace");

    // Step 7: Verify workspace isolation -- prepare a second workspace from
    // the same starting point and confirm the agent's changes are NOT visible.
    log_to_file(&log_path, "Step 7: verifying workspace isolation");
    let workspace2 = provider
        .prepare_workspace(&build_sp, WorkingCopyMode::Worktree)
        .await
        .expect("prepare second workspace should succeed");

    assert!(
        !workspace2.exec_path.join("agent-output.txt").exists(),
        "agent output should NOT exist in a fresh workspace (isolation violated)"
    );
    // The second workspace should still have the build output.
    assert!(
        workspace2.exec_path.join("build-output.txt").exists(),
        "build output should exist in the second workspace"
    );

    // Step 8: Delete the starting point and verify it is gone.
    log_to_file(&log_path, "Step 8: deleting starting point");
    provider.delete(&build_sp.id).await.expect("delete should succeed");

    let get_result = provider.get(&build_sp.id).await;
    assert!(get_result.is_err(), "get should fail after deletion");

    // Verify the clean-clone starting point can also be deleted.
    provider.delete(&clone_sp.id).await.expect("delete clone sp should succeed");
    assert!(
        provider.get(&clone_sp.id).await.is_err(),
        "get should fail after clone sp deletion"
    );

    log_to_file(&log_path, "=== PASSED ===");
}

/// Multiple agents launched from the same starting point each get isolated
/// workspace branches.
///
/// Verifies that:
/// 1. The build command executes **exactly once** (during starting point
///    creation, not again during `prepare_workspace`). This is enforced via an
///    external counter file that lives outside the workspace/snapshot. Each
///    build invocation increments the counter, so a value of "1" after all
///    workspaces are prepared proves the build ran exactly once.
/// 2. All agents share the resulting build artifacts.
/// 3. Modifications in one workspace do not leak to others.
///
/// **e2e**: full CLI-equivalent path + multiple agent workspaces.
/// **mocks**: simulated build command that writes a unique marker file and
///            increments an external counter.
#[tokio::test]
async fn e2e_multi_agent_starting_point_sharing() {
    let log_path = setup_test_log("e2e_multi_agent_starting_point_sharing");
    log_to_file(&log_path, "=== e2e_multi_agent_starting_point_sharing ===");

    // -- Setup --
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());
    let repo_url = repo_dir.path().to_str().unwrap();

    // The external tally file lives in the OS temp dir, outside any workspace
    // or snapshot, so it persists across build invocations and is NOT captured
    // in the git snapshot. Every execution of the build command appends one
    // line to it, so the line count IS the number of times the build ran.
    //
    // The command below is spelled so that BOTH interpreters Agent Harbor uses
    // for `build-command` accept it verbatim: `sh -c` on Unix and
    // `%ComSpec% /C` on Windows (see `ah_starting_point::build_shell`).
    // `echo`, `>>` and `&&` mean the same thing in each; POSIX-only arithmetic
    // (`$(( ))`, `$(cat …)`, `2>/dev/null`) would silently make this test a
    // check of "is MSYS installed on this developer's box", which is exactly
    // the portability defect the interpreter contract exists to prevent. The
    // path is wrapped in double quotes so spaces in user names
    // (`C:\Users\First Last\…`) do not break the parse; the native separators
    // are kept, since both interpreters take the path verbatim.
    let counter_path = std::env::temp_dir().join(format!(
        "ah-e2e-build-counter-{}-multi-agent-sharing",
        std::process::id()
    ));
    let counter_file = counter_path.to_string_lossy().to_string();
    // Clean up any stale tally from a previous test run.
    let _ = std::fs::remove_file(&counter_file);

    // Step 1: Create a starting point with a build command that:
    //   (a) Appends one `ran` line to the external tally file.
    //   (b) Appends one `marker` line to `build-marker.txt` inside the workspace.
    // Because the tally file is external to the workspace, it survives across
    // any hypothetical re-invocations of the build command, making the
    // "exactly once" assertion robust even if the build command were
    // deterministic per-process. `build-marker.txt` is captured IN the
    // snapshot, so its line count independently records how many times the
    // build ran while producing this starting point.
    log_to_file(
        &log_path,
        "Step 1: creating clean build with marker and external run tally",
    );
    let build_command = format!(r#"echo ran>>"{counter_file}" && echo marker>>build-marker.txt"#);
    let build_config = BuildConfig {
        build_command,
        env: Default::default(),
        timeout: None,
    };
    let sp = provider
        .create_clean_build(repo_url, &commit, &build_config)
        .await
        .expect("create_clean_build should succeed");

    // Step 2: Prepare workspace A from the starting point.
    log_to_file(&log_path, "Step 2: preparing workspace A");
    let ws_a = provider
        .prepare_workspace(&sp, WorkingCopyMode::Worktree)
        .await
        .expect("prepare workspace A should succeed");

    // Step 3: Prepare workspace B from the SAME starting point.
    log_to_file(&log_path, "Step 3: preparing workspace B");
    let ws_b = provider
        .prepare_workspace(&sp, WorkingCopyMode::Worktree)
        .await
        .expect("prepare workspace B should succeed");

    // Step 4: Assert the build ran exactly once by counting the lines the
    // build appended to the external tally. This is the key property over a
    // naive marker: `format!("marker-{}", std::process::id())` would produce
    // the same value on every invocation within the same process, making it
    // impossible to distinguish one execution from two.
    log_to_file(
        &log_path,
        "Step 4: asserting build ran exactly once via external tally",
    );
    let tally = std::fs::read_to_string(&counter_file)
        .expect("external run-tally file should exist after build");
    let runs = tally_lines(&tally);
    assert_eq!(
        runs,
        vec!["ran"],
        "the build command should have executed exactly once, but the external tally is {tally:?}"
    );

    // Step 5: Verify both workspaces have the marker file with identical
    // content. Since the build ran exactly once, the snapshot's marker must
    // hold exactly one line, and both workspaces must see the same bytes.
    log_to_file(&log_path, "Step 5: verifying shared build artifacts");
    let marker_a = std::fs::read_to_string(ws_a.exec_path.join("build-marker.txt"))
        .expect("read marker from workspace A");
    let marker_b = std::fs::read_to_string(ws_b.exec_path.join("build-marker.txt"))
        .expect("read marker from workspace B");
    assert_eq!(
        tally_lines(&marker_a),
        vec!["marker"],
        "workspace A's marker must record exactly one build execution, got {marker_a:?}"
    );
    assert_eq!(
        marker_a, marker_b,
        "both workspaces must see byte-identical build artifacts from the one shared build"
    );

    // Both should also have the original tracked files.
    assert!(
        ws_a.exec_path.join("README.md").exists(),
        "workspace A should have README.md"
    );
    assert!(
        ws_b.exec_path.join("README.md").exists(),
        "workspace B should have README.md"
    );

    // Step 6: Modify a file in workspace A.
    log_to_file(&log_path, "Step 6: modifying workspace A");
    std::fs::write(ws_a.exec_path.join("agent-a.txt"), "agent A was here")
        .expect("write agent A file");
    // Also modify an existing file to verify deep isolation.
    std::fs::write(ws_a.exec_path.join("README.md"), "# Modified by Agent A\n")
        .expect("modify README in workspace A");

    // Step 7: Verify workspace B is NOT affected by workspace A's changes.
    log_to_file(&log_path, "Step 7: verifying workspace B isolation");
    assert!(
        !ws_b.exec_path.join("agent-a.txt").exists(),
        "agent A's file should NOT appear in workspace B"
    );
    let readme_b = std::fs::read_to_string(ws_b.exec_path.join("README.md"))
        .expect("read README from workspace B");
    assert_eq!(
        readme_b, "# E2E Test Repo\n",
        "workspace B's README should be unmodified"
    );

    // Step 8: Verify the original starting point is NOT affected.
    // We do this by preparing yet another workspace (C) and checking it has
    // clean state.
    log_to_file(&log_path, "Step 8: verifying starting point integrity");
    let ws_c = provider
        .prepare_workspace(&sp, WorkingCopyMode::Worktree)
        .await
        .expect("prepare workspace C should succeed");
    assert!(
        !ws_c.exec_path.join("agent-a.txt").exists(),
        "agent A's file should NOT appear in a fresh workspace"
    );
    let readme_c = std::fs::read_to_string(ws_c.exec_path.join("README.md"))
        .expect("read README from workspace C");
    assert_eq!(
        readme_c, "# E2E Test Repo\n",
        "workspace C's README should be the original"
    );

    // Step 9: Verify the external tally STILL records one run even after
    // preparing workspace C (i.e., `prepare_workspace` never re-runs the build).
    log_to_file(
        &log_path,
        "Step 9: re-checking external run tally after workspace C",
    );
    let tally_final =
        std::fs::read_to_string(&counter_file).expect("external run-tally file should still exist");
    assert_eq!(
        tally_lines(&tally_final),
        vec!["ran"],
        "the build command should still have executed exactly once after preparing workspace C, \
         but the external tally is {tally_final:?}"
    );

    // Clean up the external counter file.
    let _ = std::fs::remove_file(&counter_file);

    log_to_file(&log_path, "=== PASSED ===");
}

/// Concurrent task launches from the same starting point do not corrupt
/// shared state.
///
/// Spawns multiple concurrent `prepare_workspace` calls and verifies that:
/// 1. All calls succeed without errors.
/// 2. All resulting workspaces are independent.
/// 3. Modifying one workspace does not affect others.
/// 4. The starting point remains intact after all concurrent access.
///
/// # Why multi-threaded tokio (OS threads) rather than separate OS processes
///
/// The spec calls for "concurrent processes" to stress-test filesystem state
/// corruption. We use tokio's multi-threaded runtime (`worker_threads = 4`)
/// instead of forking separate OS processes for several reasons:
///
/// 1. **Filesystem contention is the same.** The property under test is
///    whether concurrent `prepare_workspace` calls corrupt shared filesystem
///    state (e.g., the shadow repo, worktree bookkeeping, git refs). OS
///    threads accessing the same filesystem paths produce identical contention
///    patterns to OS processes -- the kernel's VFS layer, inode locks, and
///    directory entry caches do not distinguish between threads in the same
///    process and threads in different processes.
///
/// 2. **External processes are still exercised.** Each `prepare_workspace`
///    call invokes real `git` subprocesses (`git worktree add`, `git
///    checkout`, etc.). These are genuine OS processes that run concurrently,
///    so the test does exercise cross-process filesystem contention at the
///    git level where it matters most.
///
/// 3. **Memory isolation is not relevant.** Separate OS processes would
///    provide memory isolation, but there is nothing in the
///    `StartingPointProvider` API that relies on in-process mutable state
///    shared between callers. The provider is wrapped in `Arc` and all
///    mutable state lives on disk. Therefore, memory isolation adds no
///    additional safety signal for this test.
///
/// 4. **Determinism and debuggability.** In-process concurrent tasks are
///    easier to instrument, log, and debug than a fleet of child processes
///    with separate stdout/stderr streams.
///
/// **e2e**: full CLI-equivalent path + concurrent OS threads (multi-threaded
///          tokio runtime) exercising real git subprocesses.
/// **mocks**: simulated build command.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_concurrent_starting_point_access() {
    let log_path = setup_test_log("e2e_concurrent_starting_point_access");
    log_to_file(&log_path, "=== e2e_concurrent_starting_point_access ===");

    // -- Setup --
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = std::sync::Arc::new(create_provider(work_dir.path()));
    let repo_url = repo_dir.path().to_str().unwrap();

    // Create a starting point with a build command.
    log_to_file(&log_path, "Creating clean build starting point");
    let build_config = BuildConfig {
        build_command: "echo concurrent-test > build-output.txt".to_string(),
        env: Default::default(),
        timeout: None,
    };
    let sp = provider
        .create_clean_build(repo_url, &commit, &build_config)
        .await
        .expect("create_clean_build should succeed");

    // Step 1: Launch 5 concurrent prepare_workspace calls.
    let concurrency = 5;
    log_to_file(
        &log_path,
        &format!("Step 1: launching {concurrency} concurrent prepare_workspace calls"),
    );

    let mut handles = Vec::with_capacity(concurrency);
    for i in 0..concurrency {
        let provider_clone = std::sync::Arc::clone(&provider);
        let sp_clone = sp.clone();
        let log = log_path.clone();
        handles.push(tokio::spawn(async move {
            log_to_file(&log, &format!("  task {i}: starting prepare_workspace"));
            let ws = provider_clone
                .prepare_workspace(&sp_clone, WorkingCopyMode::Worktree)
                .await
                .unwrap_or_else(|e| panic!("task {i}: prepare_workspace failed: {e}"));
            log_to_file(
                &log,
                &format!("  task {i}: workspace at {}", ws.exec_path.display()),
            );
            ws
        }));
    }

    // Step 2: Collect all workspaces.
    log_to_file(&log_path, "Step 2: collecting workspace results");
    let mut workspaces = Vec::with_capacity(concurrency);
    for (i, handle) in handles.into_iter().enumerate() {
        let ws = handle.await.unwrap_or_else(|e| panic!("task {i} panicked: {e}"));
        workspaces.push(ws);
    }

    assert_eq!(
        workspaces.len(),
        concurrency,
        "all concurrent tasks should have produced a workspace"
    );

    // Step 3: Verify all workspaces have the expected content.
    log_to_file(&log_path, "Step 3: verifying workspace contents");
    for (i, ws) in workspaces.iter().enumerate() {
        assert!(ws.exec_path.exists(), "workspace {i} should exist on disk");
        assert!(
            ws.exec_path.join("README.md").exists(),
            "workspace {i} should have README.md"
        );
        assert!(
            ws.exec_path.join("build-output.txt").exists(),
            "workspace {i} should have build output"
        );
        let content = std::fs::read_to_string(ws.exec_path.join("build-output.txt"))
            .unwrap_or_else(|e| panic!("workspace {i}: failed to read build-output.txt: {e}"));
        assert_eq!(
            content.trim(),
            "concurrent-test",
            "workspace {i} should have correct build output"
        );
    }

    // Step 4: Verify workspace independence by modifying each one uniquely.
    log_to_file(&log_path, "Step 4: verifying workspace independence");
    for (i, ws) in workspaces.iter().enumerate() {
        std::fs::write(
            ws.exec_path.join("workspace-id.txt"),
            format!("workspace-{i}"),
        )
        .unwrap_or_else(|e| panic!("workspace {i}: failed to write marker: {e}"));
    }

    // Now verify each workspace only has its own marker.
    for (i, ws) in workspaces.iter().enumerate() {
        let own_marker = std::fs::read_to_string(ws.exec_path.join("workspace-id.txt"))
            .unwrap_or_else(|e| panic!("workspace {i}: failed to read own marker: {e}"));
        assert_eq!(
            own_marker,
            format!("workspace-{i}"),
            "workspace {i} should have its own marker"
        );

        // Check that no other workspace's marker leaked in.
        for (j, other_ws) in workspaces.iter().enumerate() {
            if i == j {
                continue;
            }
            let other_marker = std::fs::read_to_string(other_ws.exec_path.join("workspace-id.txt"))
                .unwrap_or_else(|e| panic!("workspace {j}: failed to read marker: {e}"));
            assert_ne!(
                other_marker,
                format!("workspace-{i}"),
                "workspace {j} should NOT have workspace-{i}'s marker"
            );
        }
    }

    // Step 5: Verify no corruption in the starting point after concurrent access.
    log_to_file(
        &log_path,
        "Step 5: verifying starting point integrity after concurrent access",
    );
    let sp_after = provider.get(&sp.id).await.expect("starting point should still be retrievable");
    assert_eq!(sp_after.id, sp.id, "starting point ID should be unchanged");
    assert_eq!(
        sp_after.kind,
        StartingPointKind::CleanBuild,
        "starting point kind should be unchanged"
    );
    assert_eq!(
        sp_after.base_commit, commit,
        "starting point commit should be unchanged"
    );

    // Prepare one more workspace to confirm the starting point is still usable.
    let final_ws = provider
        .prepare_workspace(&sp_after, WorkingCopyMode::Worktree)
        .await
        .expect("prepare workspace after concurrent access should succeed");
    assert!(
        final_ws.exec_path.join("README.md").exists(),
        "final workspace should have README.md"
    );
    assert!(
        !final_ws.exec_path.join("workspace-id.txt").exists(),
        "final workspace should NOT have any agent marker (clean state)"
    );

    log_to_file(&log_path, "=== PASSED ===");
}
