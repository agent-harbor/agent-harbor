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
//! - `e2e_a_grant_decides_by_the_layer_that_sets_a_hook`
//! - `e2e_a_repository_does_not_let_its_agent_ask_for_domains`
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

/// `ah`, with the per-user locations it resolves (its home, its log, Git
/// worktrees, the AgentHarborFS mount and the daemon's database among them)
/// inside the test's `profile` directory. Every command of one test shares it,
/// so a cleanup finds what the create made. A test with a home of its own sets
/// `HOME`, `AH_HOME` and `AH_DAEMON_DB_PATH` to it.
fn ah(profile: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
    cmd.envs(user_profile::user_profile_env(profile));
    cmd.env("HOME", profile)
        .env("AH_HOME", profile)
        .env("AH_DAEMON_DB_PATH", profile.join("daemon.sqlite"));
    without_git_settings(&mut cmd);
    // Isolate config discovery from the developer's real environment so a stray
    // user/system config can't introduce `[branch]` hooks under our feet.
    cmd.env_remove("AH_REMOTE_SERVER");
    cmd.env_remove("AH_REST_BASE_URL");
    cmd.env_remove("AH_BRANCH_PRE_CREATE");
    cmd.env_remove("AH_BRANCH_POST_CREATE");
    cmd.env_remove("AH_BRANCH_TRUST_REPO_HOOKS");
    cmd
}

/// Keep the machine's and the account's Git settings out of `command`.
fn without_git_settings(command: &mut Command) {
    command.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
}

/// `git` in `folder`, which is its home, too.
fn git(folder: &Path) -> Command {
    let mut command = Command::new("git");
    without_git_settings(&mut command);
    command.env("HOME", folder).current_dir(folder);
    command
}

fn create_temp_git_repo() -> TempDir {
    let temp_dir = TempDir::new().expect("temp dir");
    let run = |args: &[&str]| {
        let out = git(temp_dir.path()).args(args).reliable_output().expect("git");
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

/// Remove the workspace of `json`, which a create with this `profile` and
/// `home` reported.
fn cleanup_workspace(json: &serde_json::Value, profile: &Path, home: &Path) {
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
        .env("HOME", home)
        .env("AH_HOME", home)
        .env("AH_DAEMON_DB_PATH", home.join("daemon.sqlite"))
        .reliable_output();
}

fn git_worktree_count(repo: &Path) -> usize {
    let out = git(repo)
        .args(["worktree", "list"])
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

    cleanup_workspace(&json, profile.path(), profile.path());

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
        cleanup_workspace(&ajson, profile.path(), profile.path());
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
        .env("AH_DAEMON_DB_PATH", home.path().join("daemon.sqlite"))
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
    cleanup_workspace(&json, profile.path(), home.path());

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
        .env("AH_DAEMON_DB_PATH", home.path().join("daemon.sqlite"))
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
        .env("AH_DAEMON_DB_PATH", home.path().join("daemon.sqlite"))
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
        .env("AH_DAEMON_DB_PATH", home.path().join("daemon.sqlite"))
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
    cleanup_workspace(&ajson, profile.path(), home.path());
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
    cleanup_workspace(&json, profile.path(), profile.path());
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
    cleanup_workspace(&jf, profile.path(), home.path());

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
    cleanup_workspace(&js, profile.path(), home.path());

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
        .env("AH_DAEMON_DB_PATH", home.path().join("daemon.sqlite"))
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

/// Under a third-party grant the layer that sets a hook decides: one of the
/// managed file, of a file named with `--config`, of a flag or of a variable is
/// refused, one of the user's file runs. Without a grant each of them runs.
#[cfg(unix)]
#[test]
fn e2e_a_grant_decides_by_the_layer_that_sets_a_hook() {
    let mut log = FailureLog::new("branch-m17", "grant-decides-by-the-layer");
    for (setter, refused) in [
        ("managed", Some("the managed layer sets")),
        ("cli-config", Some("the cli-config layer sets")),
        ("flag", Some("the `--branch-pre-create` flag sets")),
        ("variable", Some("the `AH_BRANCH_PRE_CREATE` variable sets")),
        ("user", None),
    ] {
        for grant in [true, false] {
            let case = format!("{setter} grant={grant}");
            let marks = TempDir::new().expect("marks");
            let repo = create_temp_git_repo();
            let profile = TempDir::new().expect("profile");
            let home = TempDir::new().expect("home");
            let hook = format!("touch '{}'", marks.path().join("the-hook").display());
            let own = home.path().join("config.toml");
            let named = home.path().join("named.toml");
            let file = if setter == "user" { &own } else { &named };
            std::fs::write(file, format!("[branch]\npre-create = \"{hook}\"\n"))
                .expect("a configuration file");

            let mut command = ah(profile.path());
            command.env_remove("AH_THIRD_PARTY_GRANT").env_remove("AH_MANAGED_CONFIG");
            if setter == "cli-config" {
                command.arg("--config").arg(&named);
            }
            command.args([
                "branch",
                "create",
                "--json",
                "--working-copy",
                "worktree",
                "--fs-snapshots",
                "git",
            ]);
            match setter {
                "managed" => {
                    command.env("AH_MANAGED_CONFIG", &named);
                }
                "flag" => {
                    command.args(["--branch-pre-create", hook.as_str()]);
                }
                "variable" => {
                    command.env("AH_BRANCH_PRE_CREATE", &hook);
                }
                _ => {}
            }
            if grant {
                command.env("AH_THIRD_PARTY_GRANT", "1");
            }
            let output = command
                .env("HOME", home.path())
                .env("AH_HOME", home.path())
                .env("AH_DAEMON_DB_PATH", home.path().join("daemon.sqlite"))
                .current_dir(repo.path())
                .reliable_output()
                .expect("run branch create");
            log.output(&case, &output);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let ran = marks_in(marks.path());
            match refused.filter(|_| grant) {
                Some(words) => {
                    assert!(ran.is_empty(), "{case}: {ran:?}");
                    assert!(!output.status.success(), "{case}");
                    assert!(stderr.contains(words), "{case}: {stderr}");
                }
                None => {
                    assert!(output.status.success(), "{case}: {stderr}");
                    assert_eq!(ran, ["the-hook"], "{case}");
                    cleanup_workspace(&parse_json(&output), profile.path(), home.path());
                }
            }
        }
    }
}

// =============================================================================
// `branch` as a list
// =============================================================================

/// A repository whose `.agents/<file>` gives `branch` as a list of two
/// commands, each of which leaves a file in `marks` when it runs.
#[cfg(unix)]
fn repo_with_a_branch_list(file: &str, marks: &Path) -> TempDir {
    let repo = create_temp_git_repo();
    // The repository is its own workspace, wherever the test's directory is.
    std::fs::write(repo.path().join(".ah-workspace"), "").expect("the workspace marker");
    std::fs::create_dir_all(repo.path().join(".agents")).expect("mk .agents");
    let command = |name: &str| format!("touch '{}'", marks.join(name).display());
    std::fs::write(
        repo.path().join(".agents").join(file),
        format!(
            "branch = [\"{}\", \"{}\"]\n",
            command("pre-create"),
            command("post-create")
        ),
    )
    .expect("the repository's configuration");
    repo
}

/// `ah branch create` in `folder`, with `--repo` when `repo` is given. It is
/// not told to trust hooks unless `consent` is set.
#[cfg(unix)]
fn branch_create_in(
    folder: &Path,
    repo: Option<&Path>,
    home: &Path,
    profile: &Path,
    consent: bool,
    grant: bool,
) -> Output {
    let mut command = ah(profile);
    if let Some(repo) = repo {
        command.arg("--repo").arg(repo);
    }
    command.env_remove("AH_THIRD_PARTY_GRANT");
    if consent {
        command.env("AH_BRANCH_TRUST_REPO_HOOKS", "1");
    }
    if grant {
        command.env("AH_THIRD_PARTY_GRANT", "1");
    }
    command
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
        ])
        .env("HOME", home)
        .env("AH_HOME", home)
        .env("AH_DAEMON_DB_PATH", home.join("daemon.sqlite"))
        .current_dir(folder)
        .reliable_output()
        .expect("run branch create")
}

/// The names of the files in `marks`.
#[cfg(unix)]
fn marks_in(marks: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(marks)
        .expect("the marks")
        .map(|entry| entry.expect("a mark").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// `ah branch create` in a repository whose configuration gives `branch` as a
/// list runs neither command, names the file and the table, and creates the
/// branch. The configuration comes from `--repo`, or, without it, from the
/// workspace file of the current folder.
#[cfg(unix)]
#[test]
fn e2e_a_branch_list_of_a_repository_sets_no_hook() {
    let mut log = FailureLog::new("branch-m17", "branch-list-sets-no-hook");
    for (file, with_repo, users_hook, grant) in [
        ("config.toml", true, false, false),
        ("config.toml", true, true, false),
        ("config.toml", true, false, true),
        ("workspace.toml", false, false, false),
        ("workspace.toml", false, false, true),
    ] {
        let case = format!("{file} --repo={with_repo} user's hook={users_hook} grant={grant}");
        let marks = TempDir::new().expect("marks");
        let repo = repo_with_a_branch_list(file, marks.path());
        let profile = TempDir::new().expect("profile");
        let home = TempDir::new().expect("home");
        if users_hook {
            std::fs::write(
                home.path().join("config.toml"),
                format!(
                    "[branch]\npre-create = \"touch '{}'\"\n",
                    marks.path().join("the-users").display()
                ),
            )
            .expect("the user's file");
        }
        let given = with_repo.then(|| repo.path());
        let output = branch_create_in(
            repo.path(),
            given,
            home.path(),
            profile.path(),
            false,
            grant,
        );
        log.output(&case, &output);
        let expected: &[&str] = if users_hook { &["the-users"] } else { &[] };
        assert_eq!(marks_in(marks.path()), expected, "{case}");
        // The control: the file was loaded, and this is what was ignored.
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!(".agents/{file}")) && stderr.contains("branch: it holds"),
            "{case}: the warning names the file and the table: {stderr}"
        );
        assert!(output.status.success(), "{case}: {stderr}");
        cleanup_workspace(&parse_json(&output), profile.path(), home.path());
    }
}

/// A consent to a hook holds for the folder and the scope it was given for: not
/// for another repository with the same hook, not for the same hook of the same
/// folder's other configuration file. A folder reached by a link is its target.
#[cfg(unix)]
#[test]
fn e2e_a_hook_consent_holds_for_one_repository_and_scope() {
    let mut log = FailureLog::new("branch-m17", "consent-for-one-repository");
    let marks = TempDir::new().expect("marks");
    let profile = TempDir::new().expect("profile");
    let mark = marks.path().join("the-hook");
    let hook = format!("[branch]\npre-create = \"touch '{}'\"\n", mark.display());
    let repository = |file: &str| {
        let repo = create_temp_git_repo();
        std::fs::write(repo.path().join(".ah-workspace"), "").expect("the workspace marker");
        std::fs::create_dir_all(repo.path().join(".agents")).expect("mk .agents");
        std::fs::write(repo.path().join(".agents").join(file), &hook).expect("the hook");
        repo
    };
    for (file, other_file, with_repo) in [
        ("config.toml", "workspace.toml", true),
        ("workspace.toml", "config.toml", false),
    ] {
        let home = TempDir::new().expect("home");
        let mut create = |label: &str, folder: &Path, with_repo: bool, consent: bool| {
            let given = with_repo.then_some(folder);
            let output =
                branch_create_in(folder, given, home.path(), profile.path(), consent, false);
            log.output(&format!("{file}: {label}"), &output);
            let ran = mark.exists();
            if ran {
                std::fs::remove_file(&mark).expect("remove the mark");
            }
            if output.status.success() {
                cleanup_workspace(&parse_json(&output), profile.path(), home.path());
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert!(
                    stderr.contains("AH_BRANCH_TRUST_REPO_HOOKS"),
                    "{file}: {label}: refused for another reason: {stderr}"
                );
            }
            assert_eq!(output.status.success(), ran, "{file}: {label}");
            ran
        };
        let one = repository(file);
        let other = repository(file);

        assert!(!create("no consent", one.path(), with_repo, false));
        assert!(create("consent given", one.path(), with_repo, true));
        assert!(create("consent stored", one.path(), with_repo, false));
        assert!(!create("other repository", other.path(), with_repo, false));

        let links = TempDir::new().expect("links");
        let link = links.path().join("one");
        std::os::unix::fs::symlink(one.path(), &link).expect("a link");
        assert!(create("through a link", &link, with_repo, false));

        // The same hook, given by the folder's other configuration file.
        let agents = one.path().join(".agents");
        std::fs::rename(agents.join(file), agents.join(other_file)).expect("rename");
        assert!(!create("the other scope", one.path(), true, false));
    }
}

/// A consent to a list of arguments does not cover a string of the same
/// letters.
#[cfg(unix)]
#[test]
fn e2e_a_hook_consent_to_a_list_does_not_cover_a_string() {
    let mut log = FailureLog::new("branch-m17", "consent-to-a-list");
    let marks = TempDir::new().expect("marks");
    let profile = TempDir::new().expect("profile");
    let home = TempDir::new().expect("home");
    let repo = create_temp_git_repo();
    std::fs::create_dir_all(repo.path().join(".agents")).expect("mk .agents");
    let config = repo.path().join(".agents/config.toml");
    let second = format!("x; touch '{}'", marks.path().join("the-hook").display());
    let mut create = |label: &str, hook: String, consent: bool| {
        std::fs::write(&config, format!("[branch]\npre-create = {hook}\n")).expect("the hook");
        let output = branch_create_in(
            repo.path(),
            Some(repo.path()),
            home.path(),
            profile.path(),
            consent,
            false,
        );
        log.output(label, &output);
        if output.status.success() {
            cleanup_workspace(&parse_json(&output), profile.path(), home.path());
        }
        output.status.success()
    };
    let list = format!("[\"true\", \"{second}\"]");
    assert!(create("consent given", list.clone(), true));
    assert!(create("consent stored", list, false));
    assert!(
        marks_in(marks.path()).is_empty(),
        "the list creates no file"
    );
    let ran = create("the string", format!("\"true\\u001f{second}\""), false);
    assert!(marks_in(marks.path()).is_empty(), "the string was run");
    assert!(!ran);
}

/// The user's own string hook never runs under a repository's interpreter, and
/// asks nothing; a repository's runs under it, and asks again when only the
/// interpreter changes.
#[cfg(unix)]
#[test]
fn e2e_a_repositorys_interpreter_runs_only_its_own_hook() {
    let mut log = FailureLog::new("branch-m17", "interpreter-of-a-repository");
    let marks = TempDir::new().expect("marks");
    let profile = TempDir::new().expect("profile");
    let home = TempDir::new().expect("home");
    let tools = TempDir::new().expect("tools");
    let repo = create_temp_git_repo();
    std::fs::create_dir_all(repo.path().join(".agents")).expect("mk .agents");
    // Each interpreter leaves a mark of its own and then runs the script.
    let interpreter = |name: &str, suffix: &str| {
        let program = tools.path().join(name);
        let mark = marks.path().join(name);
        ah_test_process_tree::write_executable(
            &program,
            format!("#!/bin/sh\ntouch '{}'\nexec sh -c \"$2\"\n", mark.display()),
        )
        .expect("an interpreter");
        format!(
            "command-execution-shell{suffix} = [\"{}\", \"-c\"]\n",
            program.display()
        )
    };
    let for_this_os = format!("-{}", std::env::consts::OS);
    let own = interpreter("own", "");
    let one = interpreter("one", &for_this_os);
    let other = interpreter("other", &for_this_os);
    let hook = format!(
        "[branch]\npre-create = \"touch '{}'\"\n",
        marks.path().join("the-hook").display()
    );
    let mut create = |label: &str, user: &str, repository: &str, consent: bool, grant: bool| {
        std::fs::write(home.path().join("config.toml"), user).expect("the user's file");
        std::fs::write(repo.path().join(".agents/config.toml"), repository)
            .expect("the repository's file");
        let output = branch_create_in(
            repo.path(),
            Some(repo.path()),
            home.path(),
            profile.path(),
            consent,
            grant,
        );
        log.output(label, &output);
        let left = marks_in(marks.path());
        for mark in &left {
            std::fs::remove_file(marks.path().join(mark)).expect("remove a mark");
        }
        assert_eq!(output.status.success(), !left.is_empty(), "{label}");
        if output.status.success() {
            cleanup_workspace(&parse_json(&output), profile.path(), home.path());
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains(r#"Value: [""#), "{label}: {stderr}");
        }
        left
    };
    // The user's hook.
    let users = format!("{own}{hook}");
    assert_eq!(
        create("the user's", &users, &one, false, false),
        ["own", "the-hook"]
    );
    assert_eq!(
        create("the default", &hook, &one, false, false),
        ["the-hook"]
    );
    assert_eq!(
        create("under a grant", &hook, &one, false, true),
        ["the-hook"]
    );
    // The repository's hook.
    let none: [&str; 0] = [];
    let (first, second) = (format!("{one}{hook}"), format!("{other}{hook}"));
    assert_eq!(create("no consent", &own, &first, false, false), none);
    assert_eq!(
        create("consent", &own, &first, true, false),
        ["one", "the-hook"]
    );
    assert_eq!(
        create("stored", &own, &first, false, false),
        ["one", "the-hook"]
    );
    assert_eq!(create("another one", &own, &second, false, false), none);
}

/// A consent stored for a scope alone names no repository and does not count.
#[cfg(unix)]
#[test]
fn e2e_a_hook_consent_without_a_repository_does_not_count() {
    let mut log = FailureLog::new("branch-m17", "consent-without-a-repository");
    let marks = TempDir::new().expect("marks");
    let profile = TempDir::new().expect("profile");
    let home = TempDir::new().expect("home");
    let repo = create_temp_git_repo();
    let command = format!("touch '{}'", marks.path().join("the-hook").display());
    write_repo_post_create(repo.path(), &command);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let consented = ah_config_types::branch::CommandHook::Shell(command)
        .audit_repr_under(&["sh".to_string(), "-c".to_string()]);
    runtime.block_on(async {
        let db = ah_local_db::Database::open_sqlite_path(
            &home.path().join("daemon.sqlite"),
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("open the database");
        ah_local_db::HookConsentStore::new(db.pool())
            .record_consent("branch.post-create", &consented, "repo")
            .await
            .expect("store a consent");
    });
    let output = branch_create_in(
        repo.path(),
        Some(repo.path()),
        home.path(),
        profile.path(),
        false,
        false,
    );
    log.output("create", &output);
    assert!(marks_in(marks.path()).is_empty());
    assert!(!output.status.success());
}

/// `ah agent start` in `repo`, with `global` options in front, of an ACP
/// command that is `agent`, a program that ends at once: the launch itself fails
/// after it.
#[cfg(unix)]
fn launch_in(repo: &Path, profile: &Path, home: &Path, agent: &Path, global: &[&str]) -> Output {
    let mut command = ah(profile);
    for name in [
        "TMUX",
        "AH_API_BASE_URL",
        "AH_TASK_MANAGER_SOCKET",
        "AH_SESSION_ID",
        "AH_RECORDER_IPC_SOCKET",
        "AH_NOTIFICATION_SOCKET",
        "AH_BRANCH_ID",
        "AH_BRANCH_PATH",
        "IN_AGENT_SHELL",
        "AH_ACP_AGENT_CMD",
        "AH_THIRD_PARTY_GRANT",
        "AH_NET_ALLOW_DYNAMIC_DOMAINS",
        "AH_NET_CONFIG_JSON",
    ] {
        command.env_remove(name);
    }
    command
        .args(global)
        .args([
            "agent",
            "start",
            "--agent",
            "acp",
            "--no-sandbox",
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
            "--prompt",
            "hi",
            "--acp-agent-cmd",
        ])
        .arg(agent)
        .env("HOME", home)
        .env("AH_HOME", home)
        .env("AH_DAEMON_DB_PATH", home.join("daemon.sqlite"))
        .env("AH_DAEMON_INPROC", "1")
        .env("AH_LEAK_GC_ENABLED", "0")
        .current_dir(repo)
        .stdin(std::process::Stdio::null())
        .reliable_output()
        .expect("run agent start")
}

/// `ah agent start` prepares its branch with `ah branch create`: started in
/// such a repository, it runs neither command and starts its agent.
#[cfg(unix)]
#[test]
fn e2e_a_launch_in_a_repository_with_a_branch_list_runs_no_hook() {
    let mut log = FailureLog::new("branch-m17", "launch-with-a-branch-list");
    let marks = TempDir::new().expect("marks");
    let repo = repo_with_a_branch_list("workspace.toml", marks.path());
    let profile = TempDir::new().expect("profile");
    let home = TempDir::new().expect("home");
    let agent = home.path().join("stand-in");
    ah_test_process_tree::write_executable(
        &agent,
        format!(
            "#!/bin/sh\ntouch '{}'\n",
            marks.path().join("the-agent").display()
        ),
    )
    .expect("the stand-in agent");
    let output = launch_in(repo.path(), profile.path(), home.path(), &agent, &[]);
    log.output("launch", &output);
    assert_eq!(marks_in(marks.path()), ["the-agent"]);
}

/// Whether an agent can ask for a network domain is the policy floor's value of
/// `network.allow-dynamic-domains`: a launch with a repository's configuration
/// offers it when the user's file does and the repository's does not say no.
#[cfg(unix)]
#[test]
fn e2e_a_repository_does_not_let_its_agent_ask_for_domains() {
    let mut log = FailureLog::new("branch-m17", "launch-with-dynamic-domains");
    let allowed = |value: bool| format!("[network]\nallow-dynamic-domains = {value}\n");
    for (label, user, repository, offered) in [
        ("a repository's yes", String::new(), allowed(true), false),
        (
            "a repository's list in the table's place",
            String::new(),
            "network = [true]\n".to_string(),
            false,
        ),
        ("the user's yes", allowed(true), String::new(), true),
        ("a repository's no", allowed(true), allowed(false), false),
    ] {
        let marks = TempDir::new().expect("marks");
        let profile = TempDir::new().expect("profile");
        let home = TempDir::new().expect("home");
        let repo = create_temp_git_repo();
        std::fs::write(home.path().join("config.toml"), user).expect("the user's file");
        std::fs::create_dir_all(repo.path().join(".agents")).expect("its directory");
        std::fs::write(repo.path().join(".agents/config.toml"), repository)
            .expect("the repository's file");
        let agent = home.path().join("stand-in");
        let mark = |name: &str| marks.path().join(name).display().to_string();
        ah_test_process_tree::write_executable(
            &agent,
            format!(
                "#!/bin/sh\ntouch '{}'\n\
                 if [ \"${{AH_NET_ALLOW_DYNAMIC_DOMAINS:-}}\" = 1 ]; then touch '{}'; fi\n",
                mark("the-agent"),
                mark("offered"),
            ),
        )
        .expect("the stand-in agent");
        let repo_path = repo.path().to_str().expect("a path");
        let output = launch_in(
            repo.path(),
            profile.path(),
            home.path(),
            &agent,
            &["--repo", repo_path],
        );
        log.output(label, &output);
        let expected: &[&str] = if offered {
            &["offered", "the-agent"]
        } else {
            &["the-agent"]
        };
        assert_eq!(marks_in(marks.path()), expected, "{label}");
    }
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
    cleanup_workspace(&parse_json(&created), profile.path(), home.path());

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

/// In a process that is in an agent's sandbox already, an untrusted repo-scope
/// post-create is not skipped. It is confined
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
        .env("AH_DAEMON_DB_PATH", home.path().join("daemon.sqlite"))
        .env("AH_BRANCH_TRUST_REPO_HOOKS", "1") // consent so the hook runs
        .env("AH_SANDBOX_MODE", "local") // activate session-sandbox confinement
        .env("AH_AGENT_SANDBOX", "1") // what every sandbox launcher sets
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
    cleanup_workspace(&json, profile.path(), home.path());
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
    let database = profile.path().join("daemon.sqlite");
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
    cleanup_workspace(&json, profile.path(), profile.path());
}
