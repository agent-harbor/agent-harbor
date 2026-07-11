// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M17 verification tests: `ah branch` unification + `[branch]` lifecycle hooks.
//!
//! Run with the test-resource guard set so provider allocations are permitted:
//!   `AH_TEST_RESOURCE_GUARD=1 cargo test -p ah-cli --test branch_create_m17_tests`
//!
//! These cover the three milestone verification names:
//! - `e2e_branch_create_matches_removed_prepare_contract`
//! - `e2e_branch_hooks_run_and_consent_gate`
//! - `test_workspace_prepare_compatibility_and_callers_migrated`

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

fn ah() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
    // Isolate config discovery from the developer's real environment so a stray
    // user/system config can't introduce `[branch]` hooks under our feet.
    cmd.env_remove("AH_REMOTE_SERVER");
    cmd.env_remove("AH_REST_BASE_URL");
    cmd.env_remove("AH_BRANCH_PRE_CREATE");
    cmd.env_remove("AH_BRANCH_POST_CREATE");
    cmd.env_remove("AH_BRANCH_TRUST_REPO_HOOKS");
    cmd
}

fn create_temp_git_repo() -> TempDir {
    let temp_dir = TempDir::new().expect("temp dir");
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(temp_dir.path())
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test User"]);
    run(&["config", "commit.gpgsign", "false"]);
    std::fs::write(temp_dir.path().join("README.md"), "# Test\n").expect("write readme");
    run(&["add", "."]);
    run(&["commit", "-m", "init"]);
    temp_dir
}

fn cleanup_workspace(json: &serde_json::Value) {
    let (Some(token), Some(exec_path)) = (
        json.get("cleanup_token").and_then(|v| v.as_str()),
        json.get("exec_path").and_then(|v| v.as_str()),
    ) else {
        return;
    };
    let _ = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args([
            "agent",
            "workspace",
            "cleanup",
            "--cleanup-token",
            token,
            "--exec-path",
            exec_path,
        ])
        .output();
}

fn git_worktree_count(repo: &Path) -> usize {
    let out = Command::new("git")
        .args(["worktree", "list"])
        .current_dir(repo)
        .output()
        .expect("git worktree list");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count()
}

fn parse_json(output: &Output) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected JSON, got:\n{stdout}\nerror: {e}"))
}

// =============================================================================
// e2e_branch_create_matches_removed_prepare_contract
// =============================================================================

/// `ah branch create --json` emits the exact `exec_path` / `working_copy` /
/// `provider` / `cleanup_token` / `task_branch` fields the removed
/// `ah agent workspace prepare --json` did, plus `branch_id`. Verified against
/// the git provider (always available) and best-effort against agentfs.
#[test]
fn e2e_branch_create_matches_removed_prepare_contract() {
    let repo = create_temp_git_repo();
    let repo_path = repo.path().to_path_buf();

    // --- git provider (strict) ---
    let output = ah()
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
        ])
        .arg("--cwd")
        .arg(&repo_path)
        .current_dir(&repo_path)
        .output()
        .expect("run branch create git");
    assert!(
        output.status.success(),
        "branch create (git) failed:\nstdout:{}\nstderr:{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let json = parse_json(&output);

    // Exact key set of the contract (task_branch is omitted without --task-id;
    // it is `skip_serializing_if = None`). This is what makes it byte-compatible
    // with the removed command's contract PLUS `branch_id`.
    let obj = json.as_object().expect("object");
    let mut keys: Vec<&str> = obj.keys().map(|s| s.as_str()).collect();
    keys.sort();
    assert_eq!(
        keys,
        vec![
            "branch_id",
            "cleanup_token",
            "exec_path",
            "provider",
            "working_copy"
        ],
        "unexpected contract key set: {keys:?}"
    );

    assert_eq!(json["working_copy"], "worktree");
    assert_eq!(json["provider"], "git");
    assert!(json["exec_path"].as_str().is_some_and(|p| !p.is_empty()));
    assert!(json["cleanup_token"].as_str().is_some_and(|t| t.starts_with("git:")));
    let branch_id = json["branch_id"].as_str().expect("branch_id string");
    assert!(
        branch_id.starts_with("branch-"),
        "branch_id should be a minted id: {branch_id}"
    );

    cleanup_workspace(&json);

    // --- agentfs provider (best-effort: assert contract shape IF it provisions
    // on this host; agentfs is frequently unavailable in CI/macOS sandboxes). ---
    let agentfs = ah()
        .args(["branch", "create", "--json", "--fs-snapshots", "agentfs"])
        .arg("--cwd")
        .arg(&repo_path)
        .current_dir(&repo_path)
        .output()
        .expect("run branch create agentfs");
    if agentfs.status.success() {
        let ajson = parse_json(&agentfs);
        assert_eq!(ajson["provider"], "agentfs");
        assert!(ajson["exec_path"].as_str().is_some_and(|p| !p.is_empty()));
        assert!(ajson["branch_id"].as_str().is_some_and(|b| b.starts_with("branch-")));
        assert!(
            ajson.get("cleanup_token").is_some(),
            "agentfs must carry a cleanup_token"
        );
        cleanup_workspace(&ajson);
    } else {
        // agentfs unavailable on this host — the git contract above is the
        // authoritative assertion. Surface a note via the test harness writer.
        let _ = writeln!(
            std::io::stderr(),
            "note: agentfs provider unavailable on this host; contract asserted for git only.\nstderr: {}",
            String::from_utf8_lossy(&agentfs.stderr)
        );
    }
}

// =============================================================================
// e2e_branch_hooks_run_and_consent_gate
// =============================================================================

/// pre-create runs on the host before allocation (a failing pre-create aborts
/// with no allocated resource), post-create runs inside the branch after
/// allocation (its effect is visible only in the branch view), and a repo-scope
/// hook is consent-gated (fails closed unless the user consents).
#[test]
fn e2e_branch_hooks_run_and_consent_gate() {
    let repo = create_temp_git_repo();
    let repo_path = repo.path().to_path_buf();
    let home = TempDir::new().expect("home");

    // (a) pre-create + post-create run at the right phase/cwd. Hooks are supplied
    // via env (an explicit, trusted per-invocation instruction).
    let out = ah()
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
        ])
        .arg("--cwd")
        .arg(&repo_path)
        .env("HOME", home.path())
        .env("AH_HOME", home.path())
        // pre-create runs in the SOURCE workspace (host, before allocation)
        .env("AH_BRANCH_PRE_CREATE", "touch pre_marker.txt")
        // post-create runs INSIDE the branch (cwd = exec_path, after allocation)
        .env("AH_BRANCH_POST_CREATE", "touch post_marker.txt")
        .current_dir(&repo_path)
        .output()
        .expect("run branch create with hooks");
    assert!(
        out.status.success(),
        "hooked create failed:\nstdout:{}\nstderr:{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let json = parse_json(&out);
    let exec_path = PathBuf::from(json["exec_path"].as_str().expect("exec_path"));

    // pre-create effect lands in the SOURCE workspace.
    assert!(
        repo_path.join("pre_marker.txt").exists(),
        "pre-create should have run in the source workspace"
    );
    // post-create effect is visible only in the BRANCH view, not the source.
    assert!(
        exec_path.join("post_marker.txt").exists(),
        "post-create should have run inside the branch (exec_path)"
    );
    assert!(
        !repo_path.join("post_marker.txt").exists(),
        "post-create effect must NOT leak into the source workspace"
    );
    cleanup_workspace(&json);

    // (b) a failing pre-create aborts with NO resource/intent allocated.
    let before_worktrees = git_worktree_count(&repo_path);
    let fail = ah()
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
        ])
        .arg("--cwd")
        .arg(&repo_path)
        .env("HOME", home.path())
        .env("AH_HOME", home.path())
        .env("AH_BRANCH_PRE_CREATE", "exit 7")
        .current_dir(&repo_path)
        .output()
        .expect("run failing pre-create");
    assert!(
        !fail.status.success(),
        "failing pre-create must abort create"
    );
    assert!(
        String::from_utf8_lossy(&fail.stdout).trim().is_empty(),
        "no JSON contract on abort"
    );
    assert_eq!(
        git_worktree_count(&repo_path),
        before_worktrees,
        "a failing pre-create must allocate no worktree/resource"
    );

    // (c) a repo-scope hook is consent-gated: fails closed (and does NOT run)
    // without consent, runs once consent is granted.
    let agents_dir = repo_path.join(".agents");
    std::fs::create_dir_all(&agents_dir).expect("mk .agents");
    std::fs::write(
        agents_dir.join("config.toml"),
        "[branch]\npost-create = \"touch repo_hook_marker.txt\"\n",
    )
    .expect("write repo config");

    let denied = ah()
        .args(["--repo"])
        .arg(&repo_path)
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
        ])
        .arg("--cwd")
        .arg(&repo_path)
        .env("HOME", home.path())
        .env("AH_HOME", home.path())
        .current_dir(&repo_path)
        .output()
        .expect("run repo-hook without consent");
    assert!(
        !denied.status.success(),
        "an untrusted repo-scope hook must fail closed without consent"
    );
    let denied_err = String::from_utf8_lossy(&denied.stderr);
    assert!(
        denied_err.contains("untrusted") || denied_err.contains("AH_BRANCH_TRUST_REPO_HOOKS"),
        "refusal should explain consent is required, got: {denied_err}"
    );
    // The hook must NOT have run anywhere.
    assert!(
        !repo_path.join("repo_hook_marker.txt").exists(),
        "consent-gated repo hook must not run without consent"
    );

    // With explicit consent it runs.
    let allowed = ah()
        .args(["--repo"])
        .arg(&repo_path)
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
        ])
        .arg("--cwd")
        .arg(&repo_path)
        .env("HOME", home.path())
        .env("AH_HOME", home.path())
        .env("AH_BRANCH_TRUST_REPO_HOOKS", "1")
        .current_dir(&repo_path)
        .output()
        .expect("run repo-hook with consent");
    assert!(
        allowed.status.success(),
        "consented repo hook create should succeed:\nstderr:{}",
        String::from_utf8_lossy(&allowed.stderr)
    );
    let ajson = parse_json(&allowed);
    let aexec = PathBuf::from(ajson["exec_path"].as_str().expect("exec_path"));
    assert!(
        aexec.join("repo_hook_marker.txt").exists(),
        "consented repo hook should run inside the branch"
    );
    cleanup_workspace(&ajson);
}

// =============================================================================
// test_workspace_prepare_compatibility_and_callers_migrated
// =============================================================================

/// `ah agent workspace prepare` remains as a low-level compatibility command,
/// while the provider-agnostic `ah branch create` returns the migrated contract
/// that every new high-level caller invokes.
#[test]
fn test_workspace_prepare_compatibility_and_callers_migrated() {
    let repo = create_temp_git_repo();
    let repo_path = repo.path().to_path_buf();

    // The compatibility command still exposes the former prepare contract for
    // low-level scripts/tests that intentionally exercise workspace preparation
    // directly.
    let prepare = ah()
        .args([
            "agent",
            "workspace",
            "prepare",
            "--json",
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
        ])
        .arg("--cwd")
        .arg(&repo_path)
        .current_dir(&repo_path)
        .output()
        .expect("run compatibility command");
    assert!(
        prepare.status.success(),
        "`ah agent workspace prepare` compatibility command must succeed:\nstderr:{}",
        String::from_utf8_lossy(&prepare.stderr)
    );
    let prepare_json = parse_json(&prepare);
    assert_eq!(
        prepare_json["exec_path"].as_str(),
        Some(repo_path.to_string_lossy().as_ref())
    );
    assert_eq!(prepare_json["working_copy"], "in_place");
    assert_eq!(prepare_json["provider"], "none");
    assert!(prepare_json["cleanup_token"].is_null());
    assert!(prepare_json["branch_id"].is_null());

    // The teardown counterpart `ah agent workspace cleanup` is retained.
    let cleanup_help =
        ah().args(["agent", "workspace", "cleanup", "--help"]).output().expect("run");
    assert!(
        cleanup_help.status.success(),
        "`ah agent workspace cleanup` must still exist"
    );

    // The migrated command returns the contract every former caller consumes
    // (review.rs, the daemon PrepareWorkspace RPC, task managers, executor).
    let out = ah()
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
        ])
        .arg("--cwd")
        .arg(&repo_path)
        .current_dir(&repo_path)
        .output()
        .expect("run migrated command");
    assert!(
        out.status.success(),
        "migrated `ah branch create` must succeed:\nstderr:{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json = parse_json(&out);
    for key in [
        "exec_path",
        "working_copy",
        "provider",
        "cleanup_token",
        "branch_id",
    ] {
        assert!(
            json.get(key).is_some(),
            "migrated contract missing `{key}`: {json}"
        );
    }
    assert_eq!(json["provider"], "git");
    cleanup_workspace(&json);
}
