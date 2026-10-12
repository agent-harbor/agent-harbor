// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah branch exec` / `ah branch enter`: does a command actually run **in the
//! branch**, and is the caller told the truth about how it ended?
//!
//! `specs/Composable-Branch-Agent-Workflow.md` builds its whole workflow on
//! `ah branch exec <BRANCH> -- CMD` — the task executor, `ah plan`, and every
//! `ah branch exec b -- ah claude …` in that document depend on four promises:
//! the command runs in the branch's working copy, it is told which branch through
//! the branch-context environment, it is executed without a shell, and **its**
//! exit status is what `ah` exits with. A launcher that silently ran in the wrong
//! directory, or reported 1 for a command that exited 7, would break the caller
//! quietly.
//!
//! These cells drive the real `ah` binary against real providers. The git cells
//! need no privileges at all. The ZFS cell (§`branch_exec_runs_in_zfs_cow_overlay_branch`)
//! is the one that proves **path preservation**: for a `cow-overlay` branch the
//! working copy is a clone mounted somewhere under `/tmp`, and the command must
//! nevertheless see it at the original repository path, with its writes landing
//! in the clone and not in the source.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const SUITE: &str = "branch-exec";

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// One `AH_HOME` for the whole test binary.
///
/// Shared deliberately, for the reason `branch_local_listing.rs` shares one:
/// every child needs `AH_HOME` pointing where its siblings wrote, and tests in
/// one binary run in parallel, so a per-test home would have them overwrite each
/// other's process environment. Independence comes from a unique branch name per
/// test instead, and no assertion here counts rows.
fn ah_home() -> &'static Path {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| TempDir::new().expect("create test AH_HOME")).path()
}

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// `ah`, insulated from the developer's own environment.
///
/// Every `AH_BRANCH_*` variable is cleared: this suite asserts what the branch
/// context contains, so a value inherited from the shell that launched the test
/// runner would make a cell pass for the wrong reason. The REST target variables
/// are cleared because an ambient one would send `create`/`list` down the remote
/// path. `AH_CACHE_HOME` keeps git worktrees out of the developer's real cache.
fn ah() -> Command {
    let mut command = Command::new(ah_bin());
    insulate(&mut command);
    command
}

/// The environment [`ah`] gives every child, for commands that run `ah`
/// indirectly (through `unshare`, from inside a fake agent).
fn insulate(command: &mut Command) {
    command
        .env("AH_HOME", ah_home())
        .env("HOME", ah_home())
        .env("AH_CACHE_HOME", ah_home().join("cache"))
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_API_BASE_URL")
        .env_remove("AH_BRANCH_ID")
        .env_remove("AH_BRANCH_PATH")
        .env_remove("AH_BRANCH_EXEC_PATH")
        .env_remove("AH_BRANCH_PROVIDER")
        .env_remove("AH_BRANCH_TASK_ID")
        .env_remove("AH_SNAPSHOT_PROVIDER")
        .env_remove("AH_SNAPSHOT_CLEANUP_TOKEN")
        .env_remove("AH_BRANCH_EPHEMERAL_OWNER")
        .env_remove("AH_BRANCH_PRE_CREATE")
        .env_remove("AH_BRANCH_POST_CREATE")
        .env_remove("AH_BRANCH_TRUST_REPO_HOOKS");
}

fn run_ah(args: &[&str]) -> Output {
    ah().args(args)
        .output()
        .unwrap_or_else(|error| panic!("failed to run `ah {}`: {error}", args.join(" ")))
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

fn nanos() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("system clock").as_nanos()
}

fn unique_name(test: &str) -> String {
    format!("exec-{test}-{}-{}", std::process::id(), nanos())
}

/// A git repository with one commit, the source every branch here is made from.
fn create_temp_git_repo() -> TempDir {
    let dir = TempDir::new().expect("temp git repo");
    init_git_repo(dir.path());
    dir
}

/// `git`, resolved once from the test process's `PATH`.
///
/// A spawn error from `Command::new("git").current_dir(dir)` does not say
/// which of the two was missing: Rust reports a failed `chdir` in the child
/// exactly like a missing program (`No such file or directory`). Resolving the
/// program up front, and naming the directory in [`init_git_repo`], keeps the
/// two apart — a host run once reported "git not found" for a directory the
/// test had never created.
fn git() -> Command {
    static GIT: OnceLock<PathBuf> = OnceLock::new();
    let program = GIT.get_or_init(|| {
        which::which("git").unwrap_or_else(|error| {
            panic!(
                "`git` is not on the test process's PATH ({error}); PATH={:?}",
                std::env::var_os("PATH")
            )
        })
    });
    Command::new(program)
}

fn init_git_repo(path: &Path) {
    assert!(
        path.is_dir(),
        "init_git_repo: {} is not a directory (create it first)",
        path.display()
    );
    let run = |args: &[&str]| {
        let out = git()
            .args(args)
            .current_dir(path)
            .output()
            .unwrap_or_else(|error| panic!("git {args:?} in {}: {error}", path.display()));
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test User"]);
    run(&["config", "commit.gpgsign", "false"]);
    std::fs::write(path.join("README.md"), "# Test\n").expect("write readme");
    run(&["add", "."]);
    run(&["commit", "-m", "init"]);
}

fn git_worktree_count(repo: &Path) -> usize {
    let out = git()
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
    let stdout = stdout_of(output);
    serde_json::from_str(stdout.trim()).unwrap_or_else(|error| {
        panic!("expected JSON on stdout, got {stdout:?}: {error}");
    })
}

fn field(json: &serde_json::Value, key: &str) -> String {
    json.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("`{key}` missing from {json}"))
        .to_string()
}

/// A created branch that is deleted when the test ends, however the test ends.
///
/// Every cell here allocates a real working copy, so a panicking test must not
/// leave one behind: the next run would then see a stale `--name` and a stale
/// worktree.
struct BranchGuard {
    id: String,
}

impl Drop for BranchGuard {
    fn drop(&mut self) {
        let _ = run_ah(&["branch", "delete", &self.id]);
    }
}

/// Create a git-worktree branch of the given repository, returning its JSON
/// contract and a guard that reclaims it.
fn create_git_branch(
    repo: &Path,
    name: &str,
    log: &mut FailureLog,
) -> (serde_json::Value, BranchGuard) {
    let out = run_ah(&[
        "branch",
        "create",
        "--json",
        "--fs-snapshots",
        "git",
        "--working-copy",
        "worktree",
        "--cwd",
        repo.to_str().expect("utf-8 repo path"),
        "--name",
        name,
    ]);
    log.output("branch create", &out);
    assert!(
        out.status.success(),
        "`ah branch create` must succeed: {}",
        stderr_of(&out)
    );
    let json = parse_json(&out);
    let guard = BranchGuard {
        id: field(&json, "branch_id"),
    };
    (json, guard)
}

// ---------------------------------------------------------------------------
// exec: the working copy, the context, and the status
// ---------------------------------------------------------------------------

/// A command run by branch **id** runs in the branch's working copy and is told
/// which branch it is in, through both the spec's environment names and their
/// legacy aliases — and nothing but the command's own output reaches stdout.
#[test]
fn branch_exec_runs_argv_in_git_branch_with_branch_context() {
    let mut log = FailureLog::new(SUITE, "runs-argv-in-git-branch");
    let repo = create_temp_git_repo();
    let name = unique_name("context");
    let (json, guard) = create_git_branch(repo.path(), &name, &mut log);
    let exec_path = field(&json, "exec_path");

    let out = run_ah(&[
        "branch",
        "exec",
        &guard.id,
        "--",
        "sh",
        "-c",
        r#"pwd -P; printf '%s\n' "$AH_BRANCH_ID" "$AH_BRANCH_PATH" "$AH_SNAPSHOT_PROVIDER" "$AH_BRANCH_EXEC_PATH" "$AH_BRANCH_PROVIDER""#,
    ]);
    log.output("branch exec", &out);
    assert!(out.status.success(), "exec failed: {}", stderr_of(&out));

    let stdout = stdout_of(&out);
    let lines: Vec<&str> = stdout.lines().map(str::trim_end).collect();
    assert_eq!(
        lines.len(),
        6,
        "stdout must carry exactly the command's own output, got {lines:?}"
    );
    let canonical_exec = Path::new(&exec_path).canonicalize().expect("canonical exec_path");
    assert_eq!(
        Path::new(lines[0]),
        canonical_exec,
        "the command must run in the branch working copy"
    );
    assert_eq!(lines[1], field(&json, "branch_id"), "AH_BRANCH_ID");
    assert_eq!(lines[2], exec_path, "AH_BRANCH_PATH is the branch path");
    assert_eq!(lines[3], "git", "AH_SNAPSHOT_PROVIDER is the provider");
    assert_eq!(
        lines[4], exec_path,
        "the legacy AH_BRANCH_EXEC_PATH alias must keep working"
    );
    assert_eq!(lines[5], "git", "the legacy AH_BRANCH_PROVIDER alias");
}

/// The `--name` a branch was created with resolves to the same branch, which is
/// the handle the spec's examples use (`ah branch exec my-feature -- …`).
#[test]
fn branch_exec_resolves_the_create_name() {
    let mut log = FailureLog::new(SUITE, "resolves-the-create-name");
    let repo = create_temp_git_repo();
    let name = unique_name("byname");
    let (json, _guard) = create_git_branch(repo.path(), &name, &mut log);

    let out = run_ah(&["branch", "exec", &name, "--", "sh", "-c", "pwd -P"]);
    log.output("branch exec by name", &out);
    assert!(
        out.status.success(),
        "exec by name failed: {}",
        stderr_of(&out)
    );
    let canonical_exec = Path::new(&field(&json, "exec_path"))
        .canonicalize()
        .expect("canonical exec_path");
    assert_eq!(Path::new(stdout_of(&out).trim()), canonical_exec);
}

/// `ah branch exec` exits with **the command's** status: an exit code verbatim,
/// and a signal death as a signal death. Before this existed, `--exec` reported
/// 1 for both, so a caller could not tell a failing test suite from a crash.
#[test]
fn branch_exec_propagates_exit_status_and_signals() {
    let mut log = FailureLog::new(SUITE, "propagates-exit-status-and-signals");
    let repo = create_temp_git_repo();
    let name = unique_name("status");
    let (_json, guard) = create_git_branch(repo.path(), &name, &mut log);

    let code = run_ah(&["branch", "exec", &guard.id, "--", "sh", "-c", "exit 7"]);
    log.output("exit 7", &code);
    assert_eq!(
        code.status.code(),
        Some(7),
        "the command's exit code must reach the caller unchanged"
    );

    let signaled = run_ah(&[
        "branch",
        "exec",
        &guard.id,
        "--",
        "sh",
        "-c",
        "kill -TERM $$",
    ]);
    log.output("kill -TERM", &signaled);
    assert_eq!(
        signaled.status.signal(),
        Some(libc::SIGTERM),
        "a signal death must be propagated as a signal death, not flattened to an exit code"
    );
}

/// The command is executed directly, so shell metacharacters in its arguments
/// are literal text. Anything else would make `ah branch exec` unsafe to build
/// commands with.
#[test]
fn branch_exec_passes_argv_without_a_shell() {
    let mut log = FailureLog::new(SUITE, "passes-argv-without-a-shell");
    let repo = create_temp_git_repo();
    let name = unique_name("noshell");
    let (_json, guard) = create_git_branch(repo.path(), &name, &mut log);

    let out = run_ah(&["branch", "exec", &guard.id, "--", "printf", "%s", "$HOME;*"]);
    log.output("printf literal", &out);
    assert!(out.status.success(), "exec failed: {}", stderr_of(&out));
    assert_eq!(
        stdout_of(&out),
        "$HOME;*",
        "argv must reach the program unexpanded"
    );
}

/// A command that does not exist exits 127 (the shell's code) and says which
/// program and which branch, so the failure is not mistaken for the command
/// having run and failed.
#[test]
fn branch_exec_missing_program_exits_127() {
    let mut log = FailureLog::new(SUITE, "missing-program-exits-127");
    let repo = create_temp_git_repo();
    let name = unique_name("missing");
    let (_json, guard) = create_git_branch(repo.path(), &name, &mut log);

    let out = run_ah(&[
        "branch",
        "exec",
        &guard.id,
        "--",
        "ah-no-such-program-in-this-branch",
    ]);
    log.output("missing program", &out);
    assert_eq!(out.status.code(), Some(127), "not found must be 127");
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains("ah-no-such-program-in-this-branch") && stderr.contains(&guard.id),
        "stderr must name the program and the branch, got: {stderr}"
    );
}

/// An unknown handle — id or name — fails with exit 1 and points at the command
/// that lists the handles that do exist.
#[test]
fn branch_exec_unknown_branch_fails_naming_the_listing() {
    let mut log = FailureLog::new(SUITE, "unknown-branch-names-the-listing");
    for handle in [
        "branch-00000000-0000-4000-8000-000000000000",
        "no-such-branch-name",
    ] {
        let out = run_ah(&["branch", "exec", handle, "--", "true"]);
        log.output(handle, &out);
        assert_eq!(out.status.code(), Some(1), "an unknown handle must exit 1");
        let stderr = stderr_of(&out);
        assert!(
            stderr.contains(handle) && stderr.contains("ah branch list"),
            "stderr must name the handle and the listing, got: {stderr}"
        );
    }
}

/// `--remote-server` is refused by argument parsing rather than accepted and
/// ignored: there is no REST endpoint that runs a process in a branch, and
/// silently entering a *local* branch instead would be the wrong branch.
#[test]
fn branch_exec_refuses_remote_server() {
    let mut log = FailureLog::new(SUITE, "refuses-remote-server");
    let out = run_ah(&[
        "branch",
        "exec",
        "some-branch",
        "--remote-server",
        "http://127.0.0.1:9",
        "--",
        "true",
    ]);
    log.output("remote-server", &out);
    assert_eq!(out.status.code(), Some(2), "a usage error must exit 2");
    assert!(
        stderr_of(&out).contains("--remote-server"),
        "clap must name the rejected flag, got: {}",
        stderr_of(&out)
    );
}

/// `--json` is refused for a command that hands stdout to someone else's program.
#[test]
fn branch_exec_refuses_json() {
    let mut log = FailureLog::new(SUITE, "refuses-json");
    let out = run_ah(&["--json", "branch", "exec", "some-branch", "--", "true"]);
    log.output("json", &out);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr_of(&out).contains("--json"),
        "the refusal must name the flag, got: {}",
        stderr_of(&out)
    );
}

// ---------------------------------------------------------------------------
// create: the name is a handle, and it is checked before anything is allocated
// ---------------------------------------------------------------------------

/// A duplicate `--name` is refused **before** the second workspace is allocated:
/// the worktree count is unchanged, so the failed create leaked nothing.
#[test]
fn branch_exec_duplicate_name_is_refused_before_allocation() {
    let mut log = FailureLog::new(SUITE, "duplicate-name-refused-before-allocation");
    let repo = create_temp_git_repo();
    let name = unique_name("dup");
    let (_json, guard) = create_git_branch(repo.path(), &name, &mut log);
    let after_first = git_worktree_count(repo.path());

    let out = run_ah(&[
        "branch",
        "create",
        "--json",
        "--fs-snapshots",
        "git",
        "--working-copy",
        "worktree",
        "--cwd",
        repo.path().to_str().expect("utf-8 repo path"),
        "--name",
        &name,
    ]);
    log.output("duplicate create", &out);
    assert!(!out.status.success(), "a duplicate name must be refused");
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains(&name) && stderr.contains(&guard.id),
        "the refusal must name the name and its holder, got: {stderr}"
    );
    assert_eq!(
        git_worktree_count(repo.path()),
        after_first,
        "a refused create must not have allocated a worktree"
    );
}

/// A name that cannot ever be resolved is refused up front rather than recorded
/// and then unreachable.
#[test]
fn branch_exec_names_are_validated() {
    let mut log = FailureLog::new(SUITE, "names-are-validated");
    let repo = create_temp_git_repo();
    for (name, expected) in [
        ("has a space", "single word"),
        (
            "branch-00000000-0000-4000-8000-000000000000",
            "shape of a branch id",
        ),
    ] {
        let out = run_ah(&[
            "branch",
            "create",
            "--json",
            "--fs-snapshots",
            "git",
            "--working-copy",
            "worktree",
            "--cwd",
            repo.path().to_str().expect("utf-8 repo path"),
            "--name",
            name,
        ]);
        log.output(name, &out);
        assert!(!out.status.success(), "`{name}` must be refused");
        assert!(
            stderr_of(&out).contains(expected),
            "the refusal must explain the rule ({expected}), got: {}",
            stderr_of(&out)
        );
        assert_eq!(
            git_worktree_count(repo.path()),
            1,
            "a refused name must not have allocated a worktree"
        );
    }
}

/// `create --exec` establishes the same branch context `exec` does, so a script
/// written against one works with the other.
#[test]
fn branch_exec_create_exec_exports_spec_names() {
    let mut log = FailureLog::new(SUITE, "create-exec-exports-spec-names");
    let repo = create_temp_git_repo();
    let name = unique_name("createexec");
    let out = ah()
        .args([
            "branch",
            "create",
            "--fs-snapshots",
            "git",
            "--working-copy",
            "worktree",
            "--cwd",
            repo.path().to_str().expect("utf-8 repo path"),
            "--name",
            &name,
            "--exec",
            "sh",
            "-c",
            r#"printf '%s\n' "$AH_BRANCH_PATH" "$AH_SNAPSHOT_PROVIDER"; pwd -P"#,
        ])
        .output()
        .expect("run create --exec");
    log.output("create --exec", &out);
    // Reclaim whatever it created, by name, whatever the assertions do next.
    let _guard = BranchGuard { id: name.clone() };
    assert!(
        out.status.success(),
        "create --exec failed: {}",
        stderr_of(&out)
    );

    let stdout = stdout_of(&out);
    let lines: Vec<&str> = stdout.lines().map(str::trim_end).collect();
    assert_eq!(
        lines.len(),
        3,
        "stdout must be the command's own, got {lines:?}"
    );
    assert!(
        Path::new(lines[0]).is_absolute(),
        "AH_BRANCH_PATH must be absolute, got {:?}",
        lines[0]
    );
    assert_eq!(lines[1], "git", "AH_SNAPSHOT_PROVIDER");
    assert_eq!(
        Path::new(lines[2]),
        Path::new(lines[0]).canonicalize().expect("canonical branch path"),
        "the command must run in the branch path it was told about"
    );
}

/// The listing shows the handle and the working copy of a branch whose provider
/// records no ledger obligation at all — the case that used to print nothing, so
/// a user could create a branch and then not be able to name it.
#[test]
fn branch_exec_list_shows_git_branch_name_and_path() {
    let mut log = FailureLog::new(SUITE, "list-shows-name-and-path");
    let repo = create_temp_git_repo();
    let name = unique_name("listed");
    let (json, guard) = create_git_branch(repo.path(), &name, &mut log);
    let exec_path = field(&json, "exec_path");

    let human = run_ah(&["branch", "list"]);
    log.output("branch list", &human);
    assert!(human.status.success(), "list failed: {}", stderr_of(&human));
    let text = stdout_of(&human);
    for expected in [guard.id.as_str(), name.as_str(), exec_path.as_str(), "git"] {
        assert!(
            text.contains(expected),
            "`ah branch list` must show {expected:?}, got:\n{text}"
        );
    }

    let machine = run_ah(&["--json", "branch", "list"]);
    log.output("branch list --json", &machine);
    let branches = parse_json(&machine);
    let row = branches
        .get("branches")
        .and_then(|b| b.as_array())
        .expect("branches array")
        .iter()
        .find(|row| row.get("branch_id").and_then(|v| v.as_str()) == Some(guard.id.as_str()))
        .unwrap_or_else(|| panic!("the branch must be listed: {branches}"));
    assert_eq!(field(row, "name"), name);
    assert_eq!(field(row, "exec_path"), exec_path);
    assert_eq!(field(row, "provider"), "git");
}

/// `ah branch rm --yes` — the cleanup command the agentic guide teaches —
/// reclaims a git-worktree branch exactly as `ah branch delete` does.
///
/// A git worktree records its cleanup obligation in the branch's cleanup token,
/// not in the resource-intent ledger (`specs/CLI/snapshot.md` § `list`). `rm`
/// used to reap the ledger only, find nothing, print "No resources found",
/// **retire the branch anyway** and exit 0 — leaving the worktree on disk with
/// no `ah` command left that could reclaim it, because `delete` then refused a
/// branch that "was already deleted"
/// (`issues/2026-10-07-branch-rm-retires-a-worktree-branch-without-reclaiming-it.md`).
#[test]
fn branch_rm_reclaims_a_git_worktree_branch() {
    let mut log = FailureLog::new(SUITE, "rm-reclaims-worktree");
    let repo = create_temp_git_repo();
    let name = unique_name("rm-reclaims");
    let (json, guard) = create_git_branch(repo.path(), &name, &mut log);
    let exec_path = PathBuf::from(field(&json, "exec_path"));
    assert_eq!(
        git_worktree_count(repo.path()),
        2,
        "premise: the branch added a worktree"
    );

    let removed = ah()
        .args(["branch", "rm", "--yes", &guard.id])
        .stdin(Stdio::null())
        .output()
        .expect("run `ah branch rm --yes`");
    log.output("branch rm --yes", &removed);
    assert!(
        removed.status.success(),
        "`ah branch rm --yes` must reclaim a git-worktree branch: {}",
        stderr_of(&removed)
    );
    assert!(
        !stdout_of(&removed).contains("No resources found"),
        "a branch whose worktree was there has a resource to report: {}",
        stdout_of(&removed)
    );
    assert!(
        !exec_path.exists(),
        "the worktree directory {} must be gone",
        exec_path.display()
    );
    assert_eq!(
        git_worktree_count(repo.path()),
        1,
        "the worktree must be reclaimed"
    );
}

/// A `rm` that was not confirmed removes nothing and **says so with its exit
/// status**. Reading an answer from a closed stdin is a refusal, not a success:
/// a script that ran `ah branch rm <id>` without `--yes` used to get
/// "Cancelled." and exit 0, indistinguishable from a removal.
#[test]
fn branch_rm_without_confirmation_fails_and_removes_nothing() {
    let mut log = FailureLog::new(SUITE, "rm-unconfirmed");
    let repo = create_temp_git_repo();
    let name = unique_name("rm-unconfirmed");
    let (json, guard) = create_git_branch(repo.path(), &name, &mut log);
    let exec_path = PathBuf::from(field(&json, "exec_path"));

    let refused = ah()
        .args(["branch", "rm", &guard.id])
        .stdin(Stdio::null())
        .output()
        .expect("run `ah branch rm`");
    log.output("branch rm (unconfirmed)", &refused);
    assert!(
        !refused.status.success(),
        "an unconfirmed rm must not exit 0: {}",
        stdout_of(&refused)
    );
    assert!(
        stderr_of(&refused).contains("--yes"),
        "the refusal names the flag that confirms: {}",
        stderr_of(&refused)
    );
    assert!(exec_path.exists(), "nothing was removed");
    let still_there = run_ah(&["branch", "exec", &guard.id, "--", "true"]);
    log.output("exec after refused rm", &still_there);
    assert!(
        still_there.status.success(),
        "the branch is still live: {}",
        stderr_of(&still_there)
    );
}

/// Deleting a branch by **name** reclaims its worktree and retires the handle: a
/// later `exec` says the branch was deleted rather than pointing at a directory
/// that is gone.
#[test]
fn branch_exec_deleted_branch_is_refused_and_worktree_reclaimed() {
    let mut log = FailureLog::new(SUITE, "deleted-branch-is-refused");
    let repo = create_temp_git_repo();
    let name = unique_name("deleted");
    let (json, guard) = create_git_branch(repo.path(), &name, &mut log);
    let exec_path = PathBuf::from(field(&json, "exec_path"));
    assert_eq!(
        git_worktree_count(repo.path()),
        2,
        "the branch must have added a worktree"
    );

    let deleted = run_ah(&["branch", "delete", &name]);
    log.output("branch delete by name", &deleted);
    assert!(
        deleted.status.success(),
        "`ah branch delete <name>` must reclaim a git-worktree branch: {}",
        stderr_of(&deleted)
    );
    assert!(
        !exec_path.exists(),
        "the worktree directory {} must be gone",
        exec_path.display()
    );
    assert_eq!(
        git_worktree_count(repo.path()),
        1,
        "the worktree must be reclaimed"
    );

    let out = run_ah(&["branch", "exec", &guard.id, "--", "true"]);
    log.output("exec after delete", &out);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr_of(&out).contains("was deleted"),
        "a deleted branch must say so, got: {}",
        stderr_of(&out)
    );
}

// ---------------------------------------------------------------------------
// enter
// ---------------------------------------------------------------------------

/// With no command, `enter` runs the user's `$SHELL` in the branch; with no
/// terminal that shell reads its script from stdin, which keeps `enter`
/// scriptable, and its exit status is the caller's.
#[test]
fn branch_enter_runs_default_shell_in_branch() {
    use std::io::Write as _;

    let mut log = FailureLog::new(SUITE, "enter-runs-default-shell");
    let repo = create_temp_git_repo();
    let name = unique_name("enter");
    let (json, guard) = create_git_branch(repo.path(), &name, &mut log);
    let exec_path = PathBuf::from(field(&json, "exec_path"));

    let mut child = ah()
        .env("SHELL", "/bin/sh")
        .args(["branch", "enter", &guard.id])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn branch enter");
    child
        .stdin
        .as_mut()
        .expect("stdin pipe")
        .write_all(b"pwd -P > entered\nexit 3\n")
        .expect("write shell script");
    let out = child.wait_with_output().expect("wait for branch enter");
    log.output("branch enter", &out);

    assert_eq!(
        out.status.code(),
        Some(3),
        "the shell's exit status is the caller's"
    );
    let entered = std::fs::read_to_string(exec_path.join("entered"))
        .expect("the shell must have run in the branch working copy");
    assert_eq!(
        Path::new(entered.trim()),
        exec_path.canonicalize().expect("canonical exec_path"),
        "the shell's cwd must be the branch working copy"
    );
}

/// `enter` with an explicit command behaves exactly like `exec`.
#[test]
fn branch_enter_runs_given_command() {
    let mut log = FailureLog::new(SUITE, "enter-runs-given-command");
    let repo = create_temp_git_repo();
    let name = unique_name("entercmd");
    let (_json, guard) = create_git_branch(repo.path(), &name, &mut log);

    let out = run_ah(&[
        "branch",
        "enter",
        &name,
        "--",
        "sh",
        "-c",
        &format!(r#"test "$AH_BRANCH_ID" = "{}""#, guard.id),
    ]);
    log.output("branch enter -- cmd", &out);
    assert!(
        out.status.success(),
        "enter must export the branch context: {}",
        stderr_of(&out)
    );
}

/// Bare `ah branch` needs a terminal to pick a branch, and says what to run
/// instead when there is none — rather than hanging or failing obscurely in a
/// script or a CI job.
#[test]
fn branch_enter_bare_without_terminal_explains_itself() {
    let mut log = FailureLog::new(SUITE, "bare-branch-without-terminal");
    let repo = create_temp_git_repo();
    let name = unique_name("bare");
    let (_json, _guard) = create_git_branch(repo.path(), &name, &mut log);

    let out = ah()
        .arg("branch")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run bare ah branch");
    log.output("bare ah branch", &out);
    assert!(
        !out.status.success(),
        "bare `ah branch` must not silently do nothing"
    );
    assert!(
        stderr_of(&out).contains("ah branch enter"),
        "it must point at the non-interactive command, got: {}",
        stderr_of(&out)
    );
}

// ---------------------------------------------------------------------------
// The path-preservation proof: a ZFS cow-overlay branch
// ---------------------------------------------------------------------------

/// **Path preservation.** For a `cow-overlay` ZFS branch the working copy is a
/// clone mounted under `/tmp/ah-zfs-clones/…`, yet the command must see the
/// branch **at the original repository path** — the behaviour
/// `specs/FS-Snapshots/FS-Snapshots-Overview.md` requires ("mount/bind so the
/// agent sees the workspace at the original repo path with CoW isolation … on
/// Linux we use ZFS/Btrfs for CoW and namespaces/binds for path preservation").
///
/// So this cell asserts both halves at once: `pwd` inside the branch is the
/// source repository's path, **and** a file written there lands in the clone and
/// not in the source. Either half alone would pass for the wrong reason — running
/// in the source would give the right `pwd` and corrupt the repository, and
/// running in the clone would isolate correctly at the wrong path.
///
/// Gating mirrors `integration_test_agent_start_fs_snapshots`: only a host with
/// no `zfs` userland skips, because `just create-test-filesystems` skips its ZFS
/// section on exactly that condition and so cannot provision the dataset there.
/// Everything after that is a hard error, so a stale environment fails loudly
/// instead of masquerading as a pass.
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn branch_exec_runs_in_zfs_cow_overlay_branch() -> anyhow::Result<()> {
    use anyhow::Context as _;

    if which::which("zfs").is_err() {
        ci_skip_tracker::skip!(
            "no ZFS userland on this host (`zfs` is not on PATH), so the ZFS test dataset \
             cannot be provisioned here at all — `just create-test-filesystems` skips its \
             ZFS section on the same condition. Runs unskipped on any unix host with OpenZFS \
             installed, the test dataset provisioned, and the privileged \
             ah-fs-snapshots-daemon running."
        );
    }

    let mut log = FailureLog::new(SUITE, "zfs-cow-overlay-path-preservation");
    let mount = ah_cli::test_config::get_zfs_test_mount_point()
        .context("`ah branch exec` ZFS path-preservation test needs a mounted ZFS test dataset")?;
    anyhow::ensure!(
        mount.is_dir(),
        "ZFS test dataset mountpoint is not a directory: {}",
        mount.display()
    );
    let dataset = ah_cli::test_config::zfs::dataset_path();
    // A mounted dataset is not enough: cloning and setting owned properties need
    // the complete delegated permission set. Fail before allocating anything so a
    // stale environment cannot look like a product regression.
    ah_cli::test_config::require_zfs_test_delegation(&dataset)?;

    // The repository must live inside the test dataset: that is the dataset the
    // privileged daemon is allowed to snapshot and clone.
    let repo = mount.join(format!("branch_exec_{}_{}", std::process::id(), nanos()));
    if repo.exists() {
        std::fs::remove_dir_all(&repo)?;
    }
    std::fs::create_dir_all(&repo)?;
    let _repo_guard = RemoveOnDrop(repo.clone());
    init_git_repo(&repo);

    let name = unique_name("zfs");
    let created = ah()
        .args([
            "branch",
            "create",
            "--json",
            "--fs-snapshots",
            "zfs",
            "--working-copy",
            "cow-overlay",
            "--cwd",
            repo.to_str().context("utf-8 repo path")?,
            "--name",
            &name,
        ])
        // The daemon socket is worktree-scoped in dev mode; forward whatever the
        // test runner resolved so the child talks to the same daemon.
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .output()
        .context("run `ah branch create --fs-snapshots zfs`")?;
    log.output("branch create zfs", &created);
    anyhow::ensure!(
        created.status.success(),
        "`ah branch create --fs-snapshots zfs --working-copy cow-overlay` failed. This test \
         needs the privileged ah-fs-snapshots-daemon running for {dataset} \
         (`just start-ah-fs-snapshots-daemon`).\nstderr:\n{}",
        stderr_of(&created)
    );
    let json = parse_json(&created);
    let guard = BranchGuard {
        id: field(&json, "branch_id"),
    };
    assert_eq!(
        field(&json, "provider"),
        "zfs",
        "the ZFS provider must be used"
    );
    let exec_path = PathBuf::from(field(&json, "exec_path"));
    assert!(
        exec_path.starts_with("/tmp/ah-zfs-clones/"),
        "a cow-overlay ZFS branch must be a clone mounted under /tmp/ah-zfs-clones, got {}",
        exec_path.display()
    );
    assert_ne!(
        exec_path, repo,
        "this test is meaningless unless the clone is at a different path from the source"
    );

    // The proof.
    let out = ah()
        .args([
            "branch",
            "exec",
            &guard.id,
            "--",
            "sh",
            "-c",
            r#"pwd -P; printf '%s\n' "$AH_SNAPSHOT_PROVIDER" "$AH_BRANCH_PATH"; echo z > exec_zfs_marker"#,
        ])
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .output()
        .context("run `ah branch exec` in the ZFS branch")?;
    log.output("branch exec zfs", &out);
    anyhow::ensure!(
        out.status.success(),
        "`ah branch exec` in a ZFS cow-overlay branch failed:\n{}",
        stderr_of(&out)
    );

    let stdout = stdout_of(&out);
    let lines: Vec<&str> = stdout.lines().map(str::trim_end).collect();
    anyhow::ensure!(
        lines.len() == 3,
        "stdout must be the command's own output, got {lines:?}"
    );
    let canonical_repo = repo.canonicalize()?;
    assert_eq!(
        Path::new(lines[0]),
        canonical_repo,
        "PATH PRESERVATION: the command must see the branch at the ORIGINAL repository path, \
         not at the clone mountpoint {}",
        exec_path.display()
    );
    assert_eq!(lines[1], "zfs", "AH_SNAPSHOT_PROVIDER");
    assert_eq!(
        Path::new(lines[2]),
        repo,
        "AH_BRANCH_PATH must be the path the working copy is visible at"
    );

    // Isolation: the write landed in the clone, and the source is untouched.
    let marker_in_clone = exec_path.join("exec_zfs_marker");
    let marker_in_source = repo.join("exec_zfs_marker");
    assert!(
        marker_in_clone.is_file(),
        "the write must land in the branch clone at {}",
        marker_in_clone.display()
    );
    assert!(
        !marker_in_source.exists(),
        "ISOLATION: the write must NOT reach the source repository at {}",
        marker_in_source.display()
    );

    // Deleting the branch reclaims the clone and retires the handle.
    let deleted = ah()
        .args(["branch", "delete", &guard.id])
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .output()
        .context("run `ah branch delete`")?;
    log.output("branch delete zfs", &deleted);
    anyhow::ensure!(
        deleted.status.success(),
        "`ah branch delete` must reclaim the ZFS closure:\n{}",
        stderr_of(&deleted)
    );

    let after = run_ah(&["branch", "exec", &guard.id, "--", "true"]);
    log.output("exec after delete", &after);
    assert_eq!(after.status.code(), Some(1));
    assert!(
        stderr_of(&after).contains("was deleted"),
        "a reclaimed branch must say so, got: {}",
        stderr_of(&after)
    );

    // Nothing of this branch may survive in the substrate.
    let leaked = zfs_datasets_mentioning(&guard.id)?;
    assert!(
        leaked.is_empty(),
        "the branch left ZFS datasets or snapshots behind: {leaked:?}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Launchers inside a branch view, on real mounts (no ZFS needed)
// ---------------------------------------------------------------------------

/// A fake `claude` (the production `AH_CLAUDE_BINARY` seam) that writes what it
/// observes to `observed` and then runs `extra` — the observable is therefore
/// where the agent ran and what it saw there.
fn fake_agent(dir: &Path, observed: &Path, extra: &str) -> PathBuf {
    let script = dir.join("fake-claude");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
             {{\n\
             echo \"pwd=$(pwd -P)\"\n\
             echo \"branch_path=$AH_BRANCH_PATH\"\n\
             {extra}\n\
             }} > '{}' 2>&1\n\
             exit 0\n",
            observed.display()
        ),
    )
    .expect("write the fake agent");
    let mut permissions = std::fs::metadata(&script).expect("stat").permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&script, permissions).expect("chmod");
    script
}

/// `key=value` lines into a lookup.
fn observations(path: &Path) -> std::collections::HashMap<String, String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Whether this host can build the unprivileged user + mount namespace the
/// portable cells stage their two "datasets" in. Probed with the real tool.
fn unshare_available() -> Result<(), String> {
    let probe = Command::new("unshare")
        .args(["-Urm", "--propagation", "private", "true"])
        .output()
        .map_err(|error| format!("`unshare` cannot be run: {error}"))?;
    if probe.status.success() {
        Ok(())
    } else {
        Err(format!(
            "`unshare -Urm` failed: {}",
            String::from_utf8_lossy(&probe.stderr).trim()
        ))
    }
}

/// **A nested launch outside the branch's view enters the view — the whole
/// dataset of it — instead of running on the source tree.**
///
/// The hole: `ah <agent> --branch` exports `AH_BRANCH_PATH=<original path>`
/// and `AH_BRANCH_EXEC_PATH=<clone>`, every descendant inherits them, and a
/// launcher that trusted them skipped workspace preparation and ran wherever
/// `AH_BRANCH_PATH` pointed. Outside the view that is the *source* tree.
///
/// Staged on real mounts without ZFS: inside `unshare -Urm`, two tmpfs
/// filesystems play the source dataset and its clone, each holding the same
/// workspace — a repository whose `.git` is a symlink to
/// `../.repo/projects/repo.git` (the repo-tool layout of
/// `issues/2026-10-12-a-sandbox-snapshots-only-its-launch-directory-…`), a
/// sibling, and Agent Harbor's state directory. The clone has one extra commit
/// and its own sibling marker. A loop-style mount below the source root stands
/// for `~/.cache/agent-harbor/btrfs_mount`.
///
/// One launch, `ah claude` with the branch variables set and the source as
/// its working directory, and every claim of the fix observed by the agent:
///
/// - `pwd` is the **original** path (path preservation);
/// - git works and `HEAD` is the clone's commit, though the git directory lies
///   outside the launch directory, and the agent's commit lands in the clone's
///   `.repo` — the dataset root is bound, not only the launch directory;
/// - the sibling is the clone's; the host's submount is still there (carried);
/// - Agent Harbor's state directory is the **host's**, and a write to it
///   reaches the host (the launcher's own state is never sent into the branch);
/// - the agent's write in the repository lands in the clone, never in the source.
///
/// @tag ah-cli
/// @tag integration
#[test]
fn a_nested_launch_outside_the_branch_view_runs_in_the_branch_at_the_original_path()
-> anyhow::Result<()> {
    if let Err(reason) = unshare_available() {
        let reason = format!(
            "unprivileged user and mount namespaces are unavailable ({reason}); the cell \
             stages its source and clone filesystems inside one. Runs on any Linux host with \
             unprivileged user namespaces."
        );
        ci_skip_tracker::skip!(reason.as_str());
    }
    let mut log = FailureLog::new(SUITE, "nested-launch-enters-branch-view");
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let observed = base.join("observed.txt");
    let after = base.join("after.txt");
    let agent = fake_agent(
        &base,
        &observed,
        r#"echo "head=$(git log -1 --format=%s 2>&1)"
echo "sibling=$(cat ../sibling/marker 2>&1)"
echo "submount=$(cat ../cache-mount/marker 2>&1)"
echo "state=$(cat "$STATE_DIR/marker" 2>&1)"
git -c user.name=agent -c user.email=agent@example.invalid commit -q --allow-empty -m agent-commit
echo agent > written-by-agent
echo agent > "$STATE_DIR/written-by-agent""#,
    );

    // Staged and observed inside one namespace: the mounts end with it. The
    // "host view after" is taken from this namespace, which is the host as far
    // as the launch is concerned.
    let script = r#"
set -eu
mkdir -p "$BASE/src" "$BASE/clone" "$BASE/home" "$BASE/sockets"
mount -t tmpfs source-dataset "$BASE/src"
mount -t tmpfs clone-dataset "$BASE/clone"
ws="$BASE/src/ws"
mkdir -p "$ws/repo" "$ws/sibling" "$ws/.repo/projects" "$ws/cache-mount" "$BASE/src/state"
git init -q "$ws/repo"
mv "$ws/repo/.git" "$ws/.repo/projects/repo.git"
ln -s ../.repo/projects/repo.git "$ws/repo/.git"
git -C "$ws/repo" -c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m initial
echo source > "$ws/sibling/marker"
echo host-state > "$BASE/src/state/marker"
cp -a "$BASE/src/." "$BASE/clone/"
echo clone > "$BASE/clone/ws/sibling/marker"
git -C "$BASE/clone/ws/repo" -c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m clone-only
mount -t tmpfs host-submount "$ws/cache-mount"
echo host-submount > "$ws/cache-mount/marker"

cd "$ws/repo"
status=0
AH_BRANCH_ID=nested-probe \
AH_BRANCH_PATH="$ws/repo" \
AH_BRANCH_EXEC_PATH="$BASE/clone/ws/repo" \
AH_HOME="$BASE/src/state" STATE_DIR="$BASE/src/state" HOME="$BASE/home" \
AH_SOCKET_DIR="$BASE/sockets" \
AH_DAEMON_PID_FILE="$BASE/src/state/server.pid" \
AH_DAEMON_CONTROL_SOCK="$BASE/src/state/control.sock" \
ANTHROPIC_API_KEY=sk-ant-not-a-real-key \
AH_CLAUDE_BINARY="$AGENT" \
  "$AH" claude --no-record --no-sandbox --non-interactive "observe where you run" || status=$?

{
  echo "ah_status=$status"
  echo "source_head=$(git -C "$ws/repo" log -1 --format=%s)"
  echo "clone_head=$(git -C "$BASE/clone/ws/repo" log -1 --format=%s)"
  echo "in_source=$(test -e "$ws/repo/written-by-agent" && echo yes || echo no)"
  echo "in_clone=$(test -e "$BASE/clone/ws/repo/written-by-agent" && echo yes || echo no)"
  echo "host_state_write=$(cat "$BASE/src/state/written-by-agent" 2>&1)"
} > "$AFTER"
"#;
    let mut command = Command::new("unshare");
    insulate(&mut command);
    let out = command
        .args(["-Urm", "--propagation", "private", "sh", "-c", script])
        .env("BASE", &base)
        .env("AH", ah_bin())
        .env("AGENT", &agent)
        .env("AFTER", &after)
        .env_remove("IN_AGENT_SHELL")
        .output()
        .expect("run the staged launch");
    log.output("staged nested launch", &out);
    let seen = observations(&observed);
    let host = observations(&after);
    std::fs::write(
        base.join("summary.txt"),
        format!("observed={seen:?}\nafter={host:?}"),
    )
    .ok();
    assert!(
        out.status.success() && host.get("ah_status").map(String::as_str) == Some("0"),
        "the staged launch failed (after={host:?}):\n{}",
        stderr_of(&out)
    );

    let repo = base.join("src/ws/repo");
    assert_eq!(
        seen.get("pwd").map(PathBuf::from),
        Some(repo.clone()),
        "PATH PRESERVATION: the agent runs at the original repository path ({seen:?})"
    );
    assert_eq!(
        seen.get("head").map(String::as_str),
        Some("clone-only"),
        "ISOLATION: the agent must see the branch, not the source tree its claim names — \
         and git must work with its directory outside the launch directory ({seen:?})"
    );
    assert_eq!(
        seen.get("sibling").map(String::as_str),
        Some("clone"),
        "DATASET ROOT: a sibling of the repository is the branch's copy ({seen:?})"
    );
    assert_eq!(
        seen.get("submount").map(String::as_str),
        Some("host-submount"),
        "a mount below the dataset root is not part of the clone and is carried over the \
         bind ({seen:?})"
    );
    assert_eq!(
        seen.get("state").map(String::as_str),
        Some("host-state"),
        "Agent Harbor's state directory stays the host's ({seen:?})"
    );
    assert_eq!(
        seen.get("branch_path").map(PathBuf::from),
        Some(repo),
        "AH_BRANCH_PATH is where the branch is visible"
    );

    assert_eq!(
        host.get("in_clone").map(String::as_str),
        Some("yes"),
        "the agent's write lands in the clone ({host:?})"
    );
    assert_eq!(
        host.get("in_source").map(String::as_str),
        Some("no"),
        "ISOLATION: the agent's write must NOT reach the source ({host:?})"
    );
    assert_eq!(
        host.get("source_head").map(String::as_str),
        Some("initial"),
        "the source repository's git directory is untouched ({host:?})"
    );
    assert_eq!(
        host.get("clone_head").map(String::as_str),
        Some("agent-commit"),
        "the agent's commit is in the clone's .repo ({host:?})"
    );
    assert_eq!(
        host.get("host_state_write").map(String::as_str),
        Some("agent"),
        "a write to Agent Harbor's state reaches the host ({host:?})"
    );
    Ok(())
}

/// **A launch that cannot confirm it is inside the branch refuses.**
///
/// `AH_BRANCH_EXEC_PATH` names a working copy this process cannot see — what a
/// launch inside a sandbox whose private `/tmp` hid the clone, or one whose
/// clone is gone, observes. The variables still claim a branch, and the old
/// launcher trusted the claim and ran the agent in `AH_BRANCH_PATH`, which here
/// is just a directory. Now it refuses, says why, and the agent never starts.
///
/// @tag ah-cli
/// @tag integration
#[test]
fn a_launch_that_cannot_confirm_its_branch_view_refuses() {
    let mut log = FailureLog::new(SUITE, "unverifiable-branch-view");
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let repo = base.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let observed = base.join("observed.txt");
    let agent = fake_agent(&base, &observed, "true");

    let out = ah()
        .args([
            "claude",
            "--no-record",
            "--no-sandbox",
            "--non-interactive",
            "observe where you run",
        ])
        .current_dir(&repo)
        .env("AH_BRANCH_ID", "unverifiable-probe")
        .env("AH_BRANCH_PATH", &repo)
        .env(
            "AH_BRANCH_EXEC_PATH",
            base.join("clone-that-is-not-visible/repo"),
        )
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_CLAUDE_BINARY", &agent)
        .env("AH_SOCKET_DIR", &base)
        .env_remove("IN_AGENT_SHELL")
        .output()
        .expect("run ah claude");
    log.output("unverifiable launch", &out);

    assert!(
        !observed.exists(),
        "the agent must not start when the launch cannot confirm it is in the branch; it ran \
         and observed: {:?}",
        std::fs::read_to_string(&observed)
    );
    assert!(!out.status.success(), "the launch must fail");
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains("refusing to launch in branch unverifiable-probe")
            && stderr.contains("clone-that-is-not-visible"),
        "the refusal names the branch and the working copy it could not see:\n{stderr}"
    );
}

// ---------------------------------------------------------------------------
// Launchers in a ZFS cow-overlay branch (needs the delegated ZFS test dataset)
// ---------------------------------------------------------------------------

/// The ZFS test dataset, its mount point and a fresh repository inside it, or
/// the reason this host cannot provide them. Gated exactly like
/// [`branch_exec_runs_in_zfs_cow_overlay_branch`].
fn zfs_test_repository(test: &str) -> anyhow::Result<Option<(String, PathBuf, RemoveOnDrop)>> {
    use anyhow::Context as _;
    if which::which("zfs").is_err() {
        return Ok(None);
    }
    let mount = ah_cli::test_config::get_zfs_test_mount_point()
        .context("the ZFS launcher cells need a mounted ZFS test dataset")?;
    let dataset = ah_cli::test_config::zfs::dataset_path();
    ah_cli::test_config::require_zfs_test_delegation(&dataset)?;
    let repo = mount.join(format!("{test}_{}_{}", std::process::id(), nanos()));
    std::fs::create_dir_all(&repo)?;
    let guard = RemoveOnDrop(repo.clone());
    Ok(Some((dataset, repo, guard)))
}

/// `ah branch create --fs-snapshots zfs --working-copy cow-overlay` of `cwd`.
fn create_zfs_branch(
    cwd: &Path,
    name: &str,
    log: &mut FailureLog,
) -> anyhow::Result<(PathBuf, BranchGuard)> {
    let created = ah()
        .args([
            "branch",
            "create",
            "--json",
            "--fs-snapshots",
            "zfs",
            "--working-copy",
            "cow-overlay",
            "--cwd",
            cwd.to_str().expect("utf-8 path"),
            "--name",
            name,
        ])
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .output()?;
    log.output("branch create zfs", &created);
    anyhow::ensure!(
        created.status.success(),
        "`ah branch create --fs-snapshots zfs` failed; the privileged ah-fs-snapshots-daemon \
         must be running (`just start-ah-fs-snapshots-daemon`):\n{}",
        stderr_of(&created)
    );
    let json = parse_json(&created);
    let exec_path = PathBuf::from(field(&json, "exec_path"));
    anyhow::ensure!(
        exec_path.starts_with("/tmp/ah-zfs-clones/"),
        "a cow-overlay ZFS branch must be a clone under /tmp/ah-zfs-clones, got {}",
        exec_path.display()
    );
    Ok((
        exec_path,
        BranchGuard {
            id: field(&json, "branch_id"),
        },
    ))
}

/// `(st_dev, st_ino)` of a directory as this process sees it, in the form
/// `stat -c %d:%i` prints, so a probe run inside a view can be compared with it.
fn dir_identity(path: &Path) -> String {
    use std::os::unix::fs::MetadataExt;
    let meta =
        std::fs::metadata(path).unwrap_or_else(|error| panic!("stat {}: {error}", path.display()));
    format!("{}:{}", meta.dev(), meta.ino())
}

/// **`ah claude --branch <zfs branch>` runs the agent at the original path,
/// on the clone — and a nested `ah sandbox` stays on the clone.**
///
/// Before: `attach_to_branch` handed the launcher the clone path as its
/// working directory, so every agent session in a branch ran under
/// `/tmp/ah-zfs-clones/…` and the dev shell's path-keyed cargo target directory
/// was cold for every session. And a nested `ah sandbox` trusted
/// `AH_BRANCH_PATH` — run outside the view, that is the live dataset.
///
/// Everything is decided **by effect**, never by mount names: the directory a
/// command runs in is compared with the clone by `(st_dev, st_ino)` (a bind
/// mount keeps both, and device numbers are not namespaced), and each command
/// writes a marker that must land in the clone and not in the source. The
/// first host run of this cell asserted `findmnt -T .` instead, and failed on a
/// correct sandbox: `findmnt` picks the mountinfo row with the longest
/// matching mount point, and `ah sandbox` self-binds its working directory
/// (still the source) *before* the clone is bound over the dataset root, so a
/// shadowed, unreachable row named the source dataset.
///
/// The test itself then runs `ah sandbox` *outside* the view with the branch's
/// variables, the shape of a process the daemon starts on the host.
///
/// @tag ah-cli
/// @tag integration
/// @tag zfs
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn launcher_in_zfs_branch_runs_at_the_original_path_and_nested_sandbox_stays_in_the_clone()
-> anyhow::Result<()> {
    let Some((_dataset, repo, _repo_guard)) = zfs_test_repository("launcher_zfs")? else {
        ci_skip_tracker::skip!(
            "no ZFS userland on this host (`zfs` is not on PATH), so the ZFS test dataset \
             cannot be provisioned. Runs with OpenZFS, the test dataset provisioned \
             (`just create-test-filesystems`) and the ah-fs-snapshots-daemon running."
        );
    };
    let mut log = FailureLog::new(SUITE, "launcher-zfs-branch");
    init_git_repo(&repo);
    let (exec_path, guard) = create_zfs_branch(&repo, &unique_name("launcher-zfs"), &mut log)?;
    let clone_id = dir_identity(&exec_path);
    let source_id = dir_identity(&repo);
    anyhow::ensure!(
        clone_id != source_id,
        "the clone and the source must be different directories ({clone_id})"
    );

    // Outside the dataset, so the agent's report is the same file inside and
    // outside the view.
    let bin = TempDir::new()?;
    let observed = bin.path().join("observed.txt");
    let agent = fake_agent(
        bin.path(),
        &observed,
        r#"echo "cwd_id=$(stat -c %d:%i .)"
echo "nested_id=$("$AH" sandbox -- sh -c 'stat -c %d:%i . && echo nested > nested_sandbox_marker' 2>"$AH_NESTED_STDERR" | tail -1)"
echo agent > launcher_zfs_marker"#,
    );
    let nested_stderr = bin.path().join("nested-sandbox.stderr");
    let out = ah()
        .args([
            "claude",
            "--branch",
            &guard.id,
            "--no-record",
            "--no-sandbox",
            "--non-interactive",
            "observe where you run",
        ])
        .current_dir(&repo)
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_CLAUDE_BINARY", &agent)
        .env("AH", ah_bin())
        .env("AH_NESTED_STDERR", &nested_stderr)
        .env_remove("IN_AGENT_SHELL")
        .output()?;
    log.output("ah claude --branch zfs", &out);
    log.note(&format!(
        "clone {} = {clone_id}, source {} = {source_id}, nested sandbox stderr: {}",
        exec_path.display(),
        repo.display(),
        std::fs::read_to_string(&nested_stderr).unwrap_or_default()
    ));
    let seen = observations(&observed);
    anyhow::ensure!(
        out.status.success(),
        "`ah claude --branch` failed (observed {seen:?}):\n{}",
        stderr_of(&out)
    );

    assert_eq!(
        seen.get("pwd").map(PathBuf::from),
        Some(repo.canonicalize()?),
        "PATH PRESERVATION: the agent runs at the original repository path, not at the clone \
         {} ({seen:?})",
        exec_path.display()
    );
    assert_eq!(
        seen.get("cwd_id"),
        Some(&clone_id),
        "the agent's working directory IS the clone (source is {source_id}) ({seen:?})"
    );
    assert_eq!(
        seen.get("nested_id"),
        Some(&clone_id),
        "a nested `ah sandbox` runs in the clone (source is {source_id}) ({seen:?}); its stderr \
         is in the failure log"
    );
    for marker in ["launcher_zfs_marker", "nested_sandbox_marker"] {
        assert!(
            exec_path.join(marker).is_file(),
            "{marker}: the write lands in the clone {}",
            exec_path.display()
        );
        assert!(
            !repo.join(marker).exists(),
            "ISOLATION: {marker} must not reach the source repository"
        );
    }

    // The daemon-started shape: the branch's variables, no view.
    let outside = ah()
        .args([
            "sandbox",
            "--",
            "sh",
            "-c",
            "stat -c %d:%i . && echo outside > outside_sandbox_marker",
        ])
        .current_dir(&repo)
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .env("AH_BRANCH_ID", &guard.id)
        .env("AH_BRANCH_PATH", &repo)
        .env("AH_BRANCH_EXEC_PATH", &exec_path)
        .output()?;
    log.output("ah sandbox outside the view", &outside);
    let landed = stdout_of(&outside).lines().last().unwrap_or_default().trim().to_string();
    assert!(
        outside.status.success(),
        "`ah sandbox` with the branch's variables outside its view must run (in the branch):\n{}",
        stderr_of(&outside)
    );
    assert_eq!(
        landed, clone_id,
        "THE HOLE: `ah sandbox` with the branch's variables but outside its view must run in \
         the clone ({clone_id}), never in the source ({source_id})"
    );
    assert!(
        exec_path.join("outside_sandbox_marker").is_file(),
        "THE HOLE: the write of a sandbox started outside the view lands in the clone"
    );
    assert!(
        !repo.join("outside_sandbox_marker").exists(),
        "THE HOLE: the write of a sandbox started outside the view must NOT reach the source"
    );
    drop(guard);
    Ok(())
}

/// **A repository whose `.git` lies outside the launch directory works inside
/// `ah sandbox` on ZFS, and its git directory is the snapshot's.**
///
/// `issues/2026-10-12-a-sandbox-snapshots-only-its-launch-directory-…`: the
/// sandbox bound only the launch directory, so `.git ->
/// ../.repo/projects/<repo>.git` resolved to the live host repository (or, in
/// a branch, to nothing). The snapshot is now bound at its dataset root.
///
/// @tag ah-cli
/// @tag integration
/// @tag zfs
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn sandbox_on_zfs_sees_a_git_dir_outside_the_launch_directory_in_the_snapshot() -> anyhow::Result<()>
{
    let Some((_dataset, workspace, _guard)) = zfs_test_repository("sandbox_gitdir")? else {
        ci_skip_tracker::skip!(
            "no ZFS userland on this host (`zfs` is not on PATH), so the ZFS test dataset \
             cannot be provisioned. Runs with OpenZFS, the test dataset provisioned \
             (`just create-test-filesystems`) and the ah-fs-snapshots-daemon running."
        );
    };
    let mut log = FailureLog::new(SUITE, "sandbox-zfs-gitdir-outside");
    let member = workspace.join("member");
    std::fs::create_dir_all(&member)?;
    init_git_repo(&member);
    std::fs::create_dir_all(workspace.join(".repo/projects"))?;
    std::fs::rename(
        member.join(".git"),
        workspace.join(".repo/projects/member.git"),
    )?;
    std::os::unix::fs::symlink("../.repo/projects/member.git", member.join(".git"))?;
    std::fs::create_dir_all(workspace.join("sibling"))?;
    let head_before = git().args(["rev-parse", "HEAD"]).current_dir(&member).output()?;

    let out = ah()
        .args([
            "sandbox",
            "--fs-snapshots",
            "zfs",
            "--",
            "sh",
            "-c",
            "git rev-parse --short HEAD && ls -d ../sibling && \
             git -c user.name=s -c user.email=s@example.invalid commit -q --allow-empty -m in-sandbox",
        ])
        .current_dir(&member)
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .output()?;
    log.output("ah sandbox --fs-snapshots zfs", &out);
    assert!(
        out.status.success(),
        "git and the sibling must both work inside the sandbox:\n{}",
        stderr_of(&out)
    );
    let head_after = git().args(["rev-parse", "HEAD"]).current_dir(&member).output()?;
    assert_eq!(
        stdout_of(&head_before),
        stdout_of(&head_after),
        "ISOLATION: the sandbox's commit went to the snapshot's .repo, not the live one"
    );
    Ok(())
}

/// `$XDG_RUNTIME_DIR` as the test process sees it, so a child resolves the same
/// dev-mode daemon socket.
fn xdg_runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })))
}

/// Every ZFS dataset or snapshot whose name mentions `needle` — the leak scan for
/// the branch this test created.
fn zfs_datasets_mentioning(needle: &str) -> anyhow::Result<Vec<String>> {
    let out = Command::new("zfs").args(["list", "-H", "-t", "all", "-o", "name"]).output()?;
    anyhow::ensure!(
        out.status.success(),
        "`zfs list` failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| line.contains(needle))
        .map(str::to_string)
        .collect())
}

/// Remove a directory tree when the test ends.
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
