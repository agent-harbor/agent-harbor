// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // test prints diagnostics (repo convention)

//! M17 verification tests: `ah branch` unification + `[branch]` lifecycle hooks.
//!
//! Run with the test-resource guard set so provider allocations are permitted:
//!   `AH_TEST_RESOURCE_GUARD=1 cargo test -p ah-cli --test branch_create_m17_tests`
//!
//! These cover the milestone verification names:
//! - `e2e_branch_create_matches_removed_prepare_contract`
//! - `e2e_branch_hooks_run_and_consent_gate`
//! - `e2e_branch_hook_persisted_consent_and_reprompt_on_change`
//! - `e2e_branch_hook_third_party_grant_refused`
//! - `e2e_config_explain_security_reports_branch_hooks`
//! - `e2e_branch_untrusted_post_create_confined_macos` (macOS only)
//! - `e2e_branch_create_branch_id_is_honoured_only_for_an_open_obligation`
//!   (Agent Session Supervision section 3.1, rule 7: the hidden `--branch-id`
//!   flag hands the allocator the branch a launch's obligation already names)
//! - `test_workspace_prepare_compatibility_and_callers_migrated`

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/user_profile.rs"]
mod user_profile;

/// `ah`, with the per-user locations it resolves (its log, Git worktrees, the
/// AgentHarborFS mount and the daemon's default database among them) inside
/// the test's `profile` directory. Every command of one test shares it, so a
/// cleanup finds what the create made.
fn ah(profile: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
    cmd.envs(user_profile::user_profile_env(profile));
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
            .reliable_output()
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

fn cleanup_workspace(json: &serde_json::Value, profile: &Path) {
    let (Some(token), Some(exec_path)) = (
        json.get("cleanup_token").and_then(|v| v.as_str()),
        json.get("exec_path").and_then(|v| v.as_str()),
    ) else {
        return;
    };
    let _ = ah(profile)
        .args([
            "agent",
            "workspace",
            "cleanup",
            "--cleanup-token",
            token,
            "--exec-path",
            exec_path,
        ])
        .reliable_output();
}

fn git_worktree_count(repo: &Path) -> usize {
    let out = Command::new("git")
        .args(["worktree", "list"])
        .current_dir(repo)
        .reliable_output()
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

/// Cross-platform equivalent of `touch <marker>` for use inside a `[branch]`
/// lifecycle hook. On Unix the hook is executed via `sh -c`, on Windows via
/// `cmd /C` — and `touch` isn't a Windows built-in, so Windows takes the
/// `type nul > <marker>` idiom that creates a zero-byte file the same way
/// `touch` does. The marker path is relative to the hook's cwd.
fn touch_hook(marker: &str) -> String {
    if cfg!(windows) {
        format!("type nul > {marker}")
    } else {
        format!("touch {marker}")
    }
}

// =============================================================================
// e2e_branch_create_matches_removed_prepare_contract
// =============================================================================

/// `ah branch create --json` emits the exact `exec_path` / `working_copy` /
/// `provider` / `cleanup_token` / `task_branch` fields the removed
/// `ah agent workspace prepare --json` did, plus `branch_id`. Verified against
/// the git provider (always available) and best-effort against agentharborfs.
#[test]
fn e2e_branch_create_matches_removed_prepare_contract() {
    let repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = repo.path().to_path_buf();

    // --- git provider (strict) ---
    let output = ah(profile.path())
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
        .reliable_output()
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

    cleanup_workspace(&json, profile.path());

    // --- agentharborfs provider (best-effort: assert contract shape IF it provisions
    // on this host; agentharborfs is frequently unavailable in CI/macOS sandboxes). ---
    let agentharborfs = ah(profile.path())
        .args([
            "branch",
            "create",
            "--json",
            "--fs-snapshots",
            "agentharborfs",
        ])
        .arg("--cwd")
        .arg(&repo_path)
        .current_dir(&repo_path)
        .reliable_output()
        .expect("run branch create agentharborfs");
    if agentharborfs.status.success() {
        let ajson = parse_json(&agentharborfs);
        assert_eq!(ajson["provider"], "agentharborfs");
        assert!(ajson["exec_path"].as_str().is_some_and(|p| !p.is_empty()));
        assert!(ajson["branch_id"].as_str().is_some_and(|b| b.starts_with("branch-")));
        assert!(
            ajson.get("cleanup_token").is_some(),
            "agentharborfs must carry a cleanup_token"
        );
        cleanup_workspace(&ajson, profile.path());
    } else {
        // agentharborfs unavailable on this host — the git contract above is the
        // authoritative assertion. Surface a note via the test harness writer.
        let _ = writeln!(
            std::io::stderr(),
            "note: agentharborfs provider unavailable on this host; contract asserted for git only.\nstderr: {}",
            String::from_utf8_lossy(&agentharborfs.stderr)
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
    let profile = TempDir::new().expect("profile");
    let repo_path = repo.path().to_path_buf();
    let home = TempDir::new().expect("home");

    // (a) pre-create + post-create run at the right phase/cwd. Hooks are supplied
    // via env (an explicit, trusted per-invocation instruction).
    let out = ah(profile.path())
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
        .env("AH_BRANCH_PRE_CREATE", touch_hook("pre_marker.txt"))
        // post-create runs INSIDE the branch (cwd = exec_path, after allocation)
        .env("AH_BRANCH_POST_CREATE", touch_hook("post_marker.txt"))
        .current_dir(&repo_path)
        .reliable_output()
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
    cleanup_workspace(&json, profile.path());

    // (b) a failing pre-create aborts with NO resource/intent allocated.
    let before_worktrees = git_worktree_count(&repo_path);
    let fail = ah(profile.path())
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
        .reliable_output()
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
        format!(
            "[branch]\npost-create = \"{}\"\n",
            touch_hook("repo_hook_marker.txt")
        ),
    )
    .expect("write repo config");

    let denied = ah(profile.path())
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
        .reliable_output()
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
    let allowed = ah(profile.path())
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
        .reliable_output()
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
    cleanup_workspace(&ajson, profile.path());
}

// =============================================================================
// test_workspace_prepare_removed_and_callers_migrated
// =============================================================================

/// The `ah agent workspace prepare` subcommand has been removed (M17). Invoking
/// it must now be rejected by clap, while the teardown counterpart
/// `ah agent workspace cleanup` is retained and the provider-agnostic
/// `ah branch create` returns the migrated contract that every production caller
/// (agent start, task manager, review) now invokes.
#[test]
fn test_workspace_prepare_removed_and_callers_migrated() {
    let repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = repo.path().to_path_buf();

    // The removed subcommand must no longer be accepted: clap reports it as an
    // unrecognized subcommand and exits non-zero.
    let prepare = ah(profile.path())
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
        .reliable_output()
        .expect("run removed subcommand");
    assert!(
        !prepare.status.success(),
        "`ah agent workspace prepare` must be rejected (removed subcommand); stdout:{}\nstderr:{}",
        String::from_utf8_lossy(&prepare.stdout),
        String::from_utf8_lossy(&prepare.stderr)
    );

    // The teardown counterpart `ah agent workspace cleanup` is retained.
    let cleanup_help = ah(profile.path())
        .args(["agent", "workspace", "cleanup", "--help"])
        .reliable_output()
        .expect("run");
    assert!(
        cleanup_help.status.success(),
        "`ah agent workspace cleanup` must still exist"
    );

    // The migrated command returns the contract every former caller consumes
    // (the executor's sub-session workspaces, the daemon PrepareWorkspace RPC, task managers, executor).
    let out = ah(profile.path())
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
        .reliable_output()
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
    cleanup_workspace(&json, profile.path());
}

// =============================================================================
// Security follow-up (M17 deferred items now completed)
// =============================================================================

/// Write a repo-scope `[branch]` config with the given `post-create` command.
fn write_repo_post_create(repo_path: &Path, command: &str) {
    let agents_dir = repo_path.join(".agents");
    std::fs::create_dir_all(&agents_dir).expect("mk .agents");
    std::fs::write(
        agents_dir.join("config.toml"),
        format!("[branch]\npost-create = \"{command}\"\n"),
    )
    .expect("write repo config");
}

/// Run `ah branch create` against a repo with a repo-scope post-create hook,
/// isolating config/state under `home`.
fn branch_create_with_repo_hook(
    repo_path: &Path,
    home: &Path,
    profile: &Path,
    consent_env: bool,
) -> Output {
    let mut cmd = ah(profile);
    cmd.args(["--repo"])
        .arg(repo_path)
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
        .arg(repo_path)
        .env("HOME", home)
        .env("AH_HOME", home)
        .env("AH_DAEMON_DB_PATH", home.join("daemon.sqlite"))
        .current_dir(repo_path);
    if consent_env {
        cmd.env("AH_BRANCH_TRUST_REPO_HOOKS", "1");
    }
    cmd.reliable_output().expect("run branch create with repo hook")
}

/// A once-consented repo hook is NOT re-prompted (consent persisted in the local
/// DB), and a CHANGED command text re-prompts — failing closed on a non-TTY
/// until re-consented.
#[test]
fn e2e_branch_hook_persisted_consent_and_reprompt_on_change() {
    let mut log = FailureLog::new("branch-m17", "persisted-consent-and-reprompt");
    let repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = repo.path().to_path_buf();
    let home = TempDir::new().expect("home");

    write_repo_post_create(&repo_path, &touch_hook("v1_marker.txt"));

    // (1) First run consents via the env override; the hook runs AND the consent
    // is persisted for this exact command text.
    let first = branch_create_with_repo_hook(&repo_path, home.path(), profile.path(), true);
    log.output("first-consented-create", &first);
    assert!(
        first.status.success(),
        "first (consented) run should succeed:\nstderr:{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let jf = parse_json(&first);
    assert!(
        PathBuf::from(jf["exec_path"].as_str().unwrap()).join("v1_marker.txt").exists(),
        "consented hook should have run"
    );
    cleanup_workspace(&jf, profile.path());

    // (2) Second run WITHOUT the env override: the identical command is already
    // consented (persisted), so it runs without re-prompting even non-TTY.
    let second = branch_create_with_repo_hook(&repo_path, home.path(), profile.path(), false);
    log.output("second-persisted-consent-create", &second);
    assert!(
        second.status.success(),
        "a previously-consented identical hook must run without re-prompting:\nstderr:{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let js = parse_json(&second);
    assert!(
        PathBuf::from(js["exec_path"].as_str().unwrap()).join("v1_marker.txt").exists(),
        "persisted-consent hook should have run"
    );
    cleanup_workspace(&js, profile.path());

    // (3) CHANGE the command text: the new text hashes differently, so prior
    // consent no longer matches → fail closed on a non-TTY (re-prompt required).
    write_repo_post_create(&repo_path, &touch_hook("v2_marker.txt"));
    let third = branch_create_with_repo_hook(&repo_path, home.path(), profile.path(), false);
    log.output("changed-hook-denied", &third);
    assert!(
        !third.status.success(),
        "a CHANGED hook command must re-prompt and fail closed non-TTY"
    );
    let err = String::from_utf8_lossy(&third.stderr);
    assert!(
        err.contains("untrusted") || err.contains("AH_BRANCH_TRUST_REPO_HOOKS"),
        "changed-command refusal should mention consent, got: {err}"
    );
    assert!(
        !repo_path.join("v2_marker.txt").exists(),
        "changed hook must not run before re-consent"
    );
}

/// Under a third-party BYOS grant, a repo-scope hook is refused REGARDLESS of
/// consent — the grant's policy floor cannot be relaxed.
#[test]
fn e2e_branch_hook_third_party_grant_refused() {
    let repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = repo.path().to_path_buf();
    let home = TempDir::new().expect("home");

    write_repo_post_create(&repo_path, &touch_hook("grant_marker.txt"));

    // Even WITH the consent env override, the third-party grant floor refuses.
    let out = ah(profile.path())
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
        .env("AH_THIRD_PARTY_GRANT", "1")
        .env("AH_BRANCH_TRUST_REPO_HOOKS", "1")
        .current_dir(&repo_path)
        .reliable_output()
        .expect("run repo hook under third-party grant");
    assert!(
        !out.status.success(),
        "a repo hook must be refused under a third-party grant even with consent"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("third-party") || err.contains("grant"),
        "refusal should cite the third-party grant floor, got: {err}"
    );
    assert!(
        !repo_path.join("grant_marker.txt").exists(),
        "grant-refused hook must not run"
    );
}

/// `ah config --explain-security` lists the `[branch]` hooks with their
/// introducing scope and consent state (NOT GRANTED before consent, GRANTED
/// after), alongside the other security-critical keys.
#[test]
fn e2e_config_explain_security_reports_branch_hooks() {
    let mut log = FailureLog::new("branch-m17", "config-explain-security-branch-hooks");
    let repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = repo.path().to_path_buf();
    let home = TempDir::new().expect("home");

    write_repo_post_create(&repo_path, &touch_hook("explain_marker.txt"));

    let explain = |home: &Path| -> Output {
        ah(profile.path())
            .args(["--repo"])
            .arg(&repo_path)
            .args(["config", "--explain-security"])
            .env("HOME", home)
            .env("AH_HOME", home)
            .env("AH_DAEMON_DB_PATH", home.join("daemon.sqlite"))
            .current_dir(&repo_path)
            .reliable_output()
            .expect("run config --explain-security")
    };

    // Before consent: the branch hook shows repo scope + NOT GRANTED.
    let before = explain(home.path());
    log.output("explain-before-consent", &before);
    assert!(
        before.status.success(),
        "explain-security should succeed:\nstderr:{}",
        String::from_utf8_lossy(&before.stderr)
    );
    let before_out = String::from_utf8_lossy(&before.stdout);
    assert!(
        before_out.contains("branch.post-create"),
        "explain-security must list branch.post-create:\n{before_out}"
    );
    assert!(
        before_out.contains("introducing scope: repo"),
        "explain-security must show the introducing scope:\n{before_out}"
    );
    assert!(
        before_out.contains("NOT GRANTED"),
        "explain-security must show consent NOT GRANTED before consent:\n{before_out}"
    );
    // Sibling security-critical keys are surfaced too.
    assert!(
        before_out.contains("sandbox.mode") && before_out.contains("secret-shielding.mode"),
        "explain-security must surface the other security-critical keys:\n{before_out}"
    );

    // Grant consent by creating the branch once with the env override (persists).
    let created = branch_create_with_repo_hook(&repo_path, home.path(), profile.path(), true);
    log.output("consented-create", &created);
    assert!(
        created.status.success(),
        "consented create should succeed:\nstderr:{}",
        String::from_utf8_lossy(&created.stderr)
    );
    cleanup_workspace(&parse_json(&created), profile.path());

    // After consent: the same hook shows GRANTED.
    let after = explain(home.path());
    log.output("explain-after-consent", &after);
    let after_out = String::from_utf8_lossy(&after.stdout);
    assert!(
        after_out.contains("branch.post-create") && after_out.contains("GRANTED"),
        "explain-security must show consent GRANTED after consent:\n{after_out}"
    );
    assert!(
        !after_out.contains("NOT GRANTED"),
        "explain-security should no longer report NOT GRANTED for the consented hook:\n{after_out}"
    );
}

/// With a session sandbox active, an untrusted repo-scope post-create is confined
/// by `sandbox-exec` to the branch `exec_path`: an in-branch write succeeds while
/// an escape write to the (sibling) source workspace is denied. macOS only.
#[cfg(target_os = "macos")]
#[test]
fn e2e_branch_untrusted_post_create_confined_macos() {
    use ah_process_output::ReliableOutput;
    if !Path::new("/usr/bin/sandbox-exec").exists() {
        let _ = writeln!(
            std::io::stderr(),
            "note: sandbox-exec unavailable; skipping confinement assertion"
        );
        return;
    }
    let repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = repo.path().to_path_buf();
    let home = TempDir::new().expect("home");

    // Hook writes an in-branch marker (allowed) and attempts to escape to the
    // source workspace (denied under confinement; `|| true` keeps the hook's
    // exit status 0 so the create still succeeds).
    let escape_target = repo_path.join("escaped_marker.txt");
    let agents_dir = repo_path.join(".agents");
    std::fs::create_dir_all(&agents_dir).expect("mk .agents");
    std::fs::write(
        agents_dir.join("config.toml"),
        format!(
            "[branch]\npost-create = \"touch inside_marker.txt; touch '{}' || true\"\n",
            escape_target.display()
        ),
    )
    .expect("write repo config");

    let out = ah(profile.path())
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
        .env("AH_BRANCH_TRUST_REPO_HOOKS", "1") // consent so the hook runs
        .env("AH_SANDBOX_MODE", "local") // activate session-sandbox confinement
        .current_dir(&repo_path)
        .reliable_output()
        .expect("run confined post-create");
    assert!(
        out.status.success(),
        "confined create should succeed:\nstderr:{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json = parse_json(&out);
    let exec_path = PathBuf::from(json["exec_path"].as_str().expect("exec_path"));

    // In-branch write is allowed.
    assert!(
        exec_path.join("inside_marker.txt").exists(),
        "confined hook's in-branch write should succeed"
    );
    // Escape write to the sibling source workspace is denied by the sandbox.
    assert!(
        !escape_target.exists(),
        "confined hook must NOT be able to write outside the branch exec_path"
    );
    cleanup_workspace(&json, profile.path());
}

/// Agent Session Supervision section 3.1, rule 7: the hidden `--branch-id` flag
/// creates the branch under an id an open session obligation already names and
/// under no other. The real `ah`, a real Git repository and a real ledger (a
/// SQLite file the child is pointed at by `AH_DAEMON_DB_PATH`); nothing is
/// mocked. Without the obligation the create is refused before any worktree
/// exists; once an open obligation names the id the same command succeeds and
/// reports that id.
#[test]
fn e2e_branch_create_branch_id_is_honoured_only_for_an_open_obligation() {
    let repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = repo.path().to_path_buf();
    let database = profile.path().join("ledger.sqlite");
    let branch_id = "branch-123e4567-e89b-12d3-a456-426614174000";
    let create = || {
        ah(profile.path())
            .env("AH_DAEMON_DB_PATH", &database)
            .args([
                "branch",
                "create",
                "--json",
                "--working-copy",
                "worktree",
                "--fs-snapshots",
                "git",
            ])
            .args(["--branch-id", branch_id])
            .arg("--cwd")
            .arg(&repo_path)
            .current_dir(&repo_path)
            .reliable_output()
            .expect("run branch create --branch-id")
    };

    let worktrees_before = git_worktree_count(&repo_path);
    let refused = create();
    assert!(
        !refused.status.success(),
        "an id no obligation names must be refused:\nstdout:{}\nstderr:{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("not named by an open session obligation"),
        "the refusal names its reason: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert_eq!(
        git_worktree_count(&repo_path),
        worktrees_before,
        "nothing is allocated for a refused id"
    );

    // The obligation the launch committed before it ran the allocator.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let db = ah_local_db::Database::open_sqlite_path(&database, &ah_local_db::PoolConfig::default())
            .await
            .expect("open the ledger");
        sqlx::query(&format!(
            "INSERT INTO session_obligations (obligation_id, org_id, session_id, branch_id, owner_id, \
             launch_surface_id, desired_progress, observed_execution, launch_capsule_revision, \
             launch_capsule_json, activation_payload_identity, payload_release_authority, \
             start_effect_root_id, admitted_at, updated_at, last_event_id) VALUES \
             ('ob-1', '{org}', 'session-1', '{branch_id}', '{branch_id}', 'rest-task', 'progressing', \
             'absent', 'rev', '{{}}', '[]', 'authority', 'root', '2026-11-14T00:00:00.000Z', \
             '2026-11-14T00:00:00.000Z', 'event')",
            org = ah_local_db::DEFAULT_TENANT_ID
        ))
        .execute(db.pool())
        .await
        .expect("commit the obligation naming the branch");
    });

    let accepted = create();
    assert!(
        accepted.status.success(),
        "the branch an open obligation names is created:\nstdout:{}\nstderr:{}",
        String::from_utf8_lossy(&accepted.stdout),
        String::from_utf8_lossy(&accepted.stderr)
    );
    let json = parse_json(&accepted);
    assert_eq!(
        json["branch_id"], branch_id,
        "the allocator used the id it was handed"
    );
    cleanup_workspace(&json, profile.path());
}
