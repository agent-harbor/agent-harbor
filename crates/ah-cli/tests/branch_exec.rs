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

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/host_zfs_isolation.rs"]
mod host_zfs_isolation;

#[cfg(target_os = "linux")]
#[path = "common/terminal_probe.rs"]
mod terminal_probe;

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
        .env_remove("AH_BRANCH_EXEC_INODE")
        .env_remove("AH_BRANCH_PROVIDER")
        .env_remove("AH_BRANCH_TASK_ID")
        .env_remove("AH_SNAPSHOT_PROVIDER")
        .env_remove("AH_SNAPSHOT_CLEANUP_TOKEN")
        .env_remove("AH_BRANCH_EPHEMERAL_OWNER")
        .env_remove("AH_BRANCH_PRE_CREATE")
        .env_remove("AH_BRANCH_POST_CREATE")
        .env_remove("AH_BRANCH_TRUST_REPO_HOOKS")
        // The suite runner turns on the hook library's debug log
        // (`scripts/run-test-suite.sh`). Request capture is on by default, so
        // the launched agent carries the capture shim, and that log would land
        // in the fake agent's `$(… 2>&1)` observations.
        .env_remove("STACKABLE_HOOKS_LOG");
}

fn run_ah(args: &[&str]) -> Output {
    ah().args(args)
        .reliable_output()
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
            .reliable_output()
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
        .reliable_output()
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

/// A created git-worktree branch that is deleted when the test ends, however
/// the test ends.
///
/// Every cell here allocates a real working copy, so a panicking test must not
/// leave one behind: the next run would then see a stale `--name` and a stale
/// worktree. A failed delete is ignored: a worktree is under the test's own
/// temporary directories. The ZFS cells use [`zfs_branch_teardown`] instead,
/// because their clones are on the shared test dataset, where nothing would
/// ever reclaim one this delete failed to remove.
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

/// `ah branch exec` stops nothing the command leaves running: the command is
/// the user's, and so is its background process
/// (`specs/Task-Resource-Management.md`, "Processes a session leaves behind" —
/// unlike an agent launch, which stops what it left in its view; see
/// `a_finished_launch_leaves_no_process_holding_the_branch_view`).
#[test]
fn branch_exec_leaves_the_commands_background_processes_running() {
    let mut log = FailureLog::new(SUITE, "leaves-background-processes-running");
    let repo = create_temp_git_repo();
    let name = unique_name("background");
    let (_json, guard) = create_git_branch(repo.path(), &name, &mut log);
    let pid_file = repo.path().join("background.pid");
    let script = format!(
        "sleep 30 </dev/null >/dev/null 2>&1 & echo $! > '{}'",
        pid_file.display()
    );
    let out = run_ah(&["branch", "exec", &guard.id, "--", "sh", "-c", &script]);
    log.output("sh -c 'sleep 30 &'", &out);
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .expect("the command wrote its background pid")
        .trim()
        .parse()
        .expect("a pid");
    // SAFETY: signal 0 only checks that the process exists.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    // SAFETY: clean up the process this test started.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    assert!(
        alive,
        "the command's background process was stopped with it"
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
        .reliable_output()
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
/// (issue `2026-10-07-branch-rm-retires-a-worktree-branch-without-reclaiming-it`, fixed in `55faa2ff58`).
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
        .reliable_output()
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
        .reliable_output()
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
    let out = child.reliable_wait_with_output().expect("wait for branch enter");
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
        .reliable_output()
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
    // Declared after the repository guard, so the branch is deleted before
    // its source directory is removed.
    let teardown = zfs_branch_teardown("branch_exec_runs_in_zfs_cow_overlay_branch", &log);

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
        .reliable_output()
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
    let branch_id = field(&json, "branch_id");
    teardown.register_branch(&branch_id);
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
            &branch_id,
            "--",
            "sh",
            "-c",
            r#"pwd -P; printf '%s\n' "$AH_SNAPSHOT_PROVIDER" "$AH_BRANCH_PATH"; echo z > exec_zfs_marker"#,
        ])
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .reliable_output()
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
        .args(["branch", "delete", &branch_id])
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .reliable_output()
        .context("run `ah branch delete`")?;
    log.output("branch delete zfs", &deleted);
    anyhow::ensure!(
        deleted.status.success(),
        "`ah branch delete` must reclaim the ZFS closure:\n{}",
        stderr_of(&deleted)
    );

    let after = run_ah(&["branch", "exec", &branch_id, "--", "true"]);
    log.output("exec after delete", &after);
    assert_eq!(after.status.code(), Some(1));
    assert!(
        stderr_of(&after).contains("was deleted"),
        "a reclaimed branch must say so, got: {}",
        stderr_of(&after)
    );

    // Nothing of this branch may survive in the substrate.
    let leaked = zfs_datasets_mentioning(&branch_id)?;
    assert!(
        leaked.is_empty(),
        "the branch left ZFS datasets or snapshots behind: {leaked:?}"
    );
    Ok(())
}

/// The terminal probe run on the host, unfiltered: the control of the
/// terminal cells (see `common/terminal_probe.rs`).
#[cfg(target_os = "linux")]
fn unfiltered_terminal_probe(
    log: &mut FailureLog,
    probe: &Path,
) -> std::collections::BTreeMap<String, String> {
    let out = Command::new("python3")
        .arg(probe)
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run the unfiltered terminal probe");
    log.output("terminal probe, unfiltered", &out);
    assert!(out.status.success(), "the unfiltered terminal probe failed");
    terminal_probe::parse(&stdout_of(&out))
}

/// **`ah branch exec` refuses terminal injection** in a ZFS `cow-overlay`
/// branch, whose bound view allows containers and installs the terminal rules
/// alone (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §10):
/// the command and its child cannot `TIOCSTI` or `TIOCLINUX` a
/// pseudo-terminal of their own, through the 64-bit entry point (upper half of
/// the request set included) or, on x86_64, the i386 and x32 ones, while
/// `TIOCGWINSZ` and an ordinary 32-bit call work; the same probe unfiltered
/// on the host is the control. Gated as
/// [`branch_exec_runs_in_zfs_cow_overlay_branch`] is; the portable cell
/// [`a_launch_in_a_branch_view_refuses_terminal_injection`] runs the same
/// view without ZFS.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn branch_exec_refuses_terminal_injection_in_a_zfs_branch() -> anyhow::Result<()> {
    use anyhow::Context as _;

    if which::which("zfs").is_err() {
        ci_skip_tracker::skip!(
            "no ZFS userland on this host (`zfs` is not on PATH), so the ZFS test dataset \
             cannot be provisioned here at all. The portable cell \
             a_launch_in_a_branch_view_refuses_terminal_injection covers the same view."
        );
    }
    let mut log = FailureLog::new(SUITE, "zfs-branch-exec-terminal-injection");
    let mount = ah_cli::test_config::get_zfs_test_mount_point()
        .context("the ZFS branch-exec terminal test needs a mounted ZFS test dataset")?;
    let dataset = ah_cli::test_config::zfs::dataset_path();
    ah_cli::test_config::require_zfs_test_delegation(&dataset)?;

    let scratch = TempDir::new()?;
    let probe = scratch.path().join("terminal_ioctl_probe.py");
    std::fs::write(&probe, terminal_probe::TERMINAL_IOCTL_PROBE)?;
    if !terminal_probe::I386_PROVEN {
        log.note("NOT PROVEN HERE: the i386 entry point (not an x86_64 machine)");
    }
    let control = unfiltered_terminal_probe(&mut log, &probe);
    if let Some(reason) = terminal_probe::inherited_filter(&control) {
        log.note(&reason);
        ci_skip_tracker::skip!(reason.as_str());
    }
    if terminal_probe::I386_PROVEN && !terminal_probe::i386_here(&control) {
        log.note("NOT PROVEN HERE: the i386 entry point (this kernel has no ia32 emulation)");
    }

    let repo = mount.join(format!(
        "branch_exec_tty_{}_{}",
        std::process::id(),
        nanos()
    ));
    if repo.exists() {
        std::fs::remove_dir_all(&repo)?;
    }
    std::fs::create_dir_all(&repo)?;
    let _repo_guard = RemoveOnDrop(repo.clone());
    init_git_repo(&repo);
    let teardown = zfs_branch_teardown(
        "branch_exec_refuses_terminal_injection_in_a_zfs_branch",
        &log,
    );

    let name = unique_name("zfs-tty");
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
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .reliable_output()
        .context("run `ah branch create --fs-snapshots zfs`")?;
    log.output("branch create zfs", &created);
    anyhow::ensure!(
        created.status.success(),
        "`ah branch create --fs-snapshots zfs --working-copy cow-overlay` failed (needs the \
         privileged ah-fs-snapshots-daemon for {dataset}):\n{}",
        stderr_of(&created)
    );
    let json = parse_json(&created);
    let branch_id = field(&json, "branch_id");
    teardown.register_branch(&branch_id);
    let exec_path = PathBuf::from(field(&json, "exec_path"));
    anyhow::ensure!(
        exec_path != repo,
        "the branch must be a clone bound over the source, not the source itself"
    );

    let script = format!(
        "python3 {} > terminal.out 2>&1 < /dev/null",
        probe.display()
    );
    let out = ah()
        .args(["branch", "exec", &branch_id, "--", "sh", "-c", &script])
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .reliable_output()
        .context("run `ah branch exec` in the ZFS branch")?;
    log.output("branch exec terminal probe", &out);
    let report = std::fs::read_to_string(exec_path.join("terminal.out")).unwrap_or_default();
    log.note(&format!("report from inside the branch:\n{report}"));
    anyhow::ensure!(
        out.status.success(),
        "`ah branch exec` of the probe failed:\n{}",
        stderr_of(&out)
    );
    let failures = terminal_probe::failures(
        &control,
        &terminal_probe::parse(&report),
        terminal_probe::Arches::With32Bit,
    );
    anyhow::ensure!(
        failures.is_empty(),
        "{}; full log: {}",
        failures.join("; "),
        log.path().display()
    );

    let deleted = ah()
        .args(["branch", "delete", &branch_id])
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .reliable_output()
        .context("run `ah branch delete`")?;
    log.output("branch delete zfs", &deleted);
    anyhow::ensure!(
        deleted.status.success(),
        "`ah branch delete` must reclaim the ZFS closure:\n{}",
        stderr_of(&deleted)
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Launchers inside a branch view, on real mounts (no ZFS needed)
// ---------------------------------------------------------------------------

/// A fake `claude` (the production `AH_CLAUDE_BINARY` seam) that writes what it
/// observes to `observed` and then runs `extra` — the observable is therefore
/// where the agent ran and what it saw there. `branch_id` is the branch the
/// launch says the agent is in: for a launch that prepared its own ZFS clone,
/// the clone's `ah:branch`, which is how its cell's teardown finds the clone.
fn fake_agent(dir: &Path, observed: &Path, extra: &str) -> PathBuf {
    let script = dir.join("fake-claude");
    ah_test_process_tree::write_executable(
        &script,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
             {{\n\
             echo \"pwd=$(pwd -P)\"\n\
             echo \"branch_path=$AH_BRANCH_PATH\"\n\
             echo \"branch_id=$AH_BRANCH_ID\"\n\
             {extra}\n\
             }} > '{}' 2>&1\n\
             exit 0\n",
            observed.display()
        ),
    )
    .expect("write the fake agent");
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
        .reliable_output()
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

/// The two "datasets" the portable cells stage, inside `unshare -Urm`: two
/// tmpfs filesystems at `$BASE/src` (the source) and `$BASE/clone` (its
/// branch), each holding the same workspace `ws` — a repository whose `.git`
/// is a symlink to `../.repo/projects/repo.git` (the repo-tool layout), a
/// sibling, and Agent Harbor's state directory. The clone has one extra commit
/// (`clone-only`) and its own sibling marker. A tmpfs mounted below the source
/// root stands for `~/.cache/agent-harbor/btrfs_mount`. `$BASE/src/home` is a
/// home directory inside the dataset with no agent directories in it.
///
/// `launch ARGS…` runs `ah claude --no-record --no-sandbox ARGS…` with the branch's variables set as `ah <agent> --branch` exports
/// them — the shape of a process that inherited them outside the view.
/// `launch_in_background ARGS…` does the same with `$!` the launcher's PID.
const STAGE_TWO_DATASETS: &str = r#"
set -eu
mkdir -p "$BASE/src" "$BASE/clone" "$BASE/home" "$BASE/sockets"
mount -t tmpfs source-dataset "$BASE/src"
mount -t tmpfs clone-dataset "$BASE/clone"
ws="$BASE/src/ws"
mkdir -p "$ws/repo" "$ws/sibling" "$ws/.repo/projects" "$ws/cache-mount" "$BASE/src/state" "$BASE/src/home"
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

launch() {
  ${LAUNCH_EXEC:-} env \
  AH_BRANCH_ID=nested-probe \
  AH_BRANCH_PATH="$ws/repo" \
  AH_BRANCH_EXEC_PATH="$BASE/clone/ws/repo" \
  AH_HOME="$BASE/src/state" STATE_DIR="$BASE/src/state" HOME="$BASE/home" \
  AH_SOCKET_DIR="$BASE/sockets" \
  AH_DAEMON_PID_FILE="$BASE/src/state/server.pid" \
  AH_DAEMON_CONTROL_SOCK="$BASE/src/state/control.sock" \
  ANTHROPIC_API_KEY=sk-ant-not-a-real-key \
  AH_CLAUDE_BINARY="$AGENT" \
    "$AH" claude --no-record --no-sandbox "$@"
}
# `launch` in the background with `$!` the launcher's own PID (a backgrounded
# function is a subshell, whose PID is not the launcher's).
launch_in_background() {
  (LAUNCH_EXEC=exec; launch "$@") &
}
"#;

/// Stage [`STAGE_TWO_DATASETS`] in a fresh user and mount namespace and run
/// `scenario` there. The mounts end with the namespace; `scenario` writes what
/// the host side observed to `$AFTER` (`$BASE/after.txt`) before it does.
fn staged_branch_launch(base: &Path, agent: &Path, scenario: &str) -> Output {
    let mut command = Command::new("unshare");
    insulate(&mut command);
    command
        .args(["-Urm", "--propagation", "private", "sh", "-c"])
        .arg(format!("{STAGE_TWO_DATASETS}\n{scenario}"))
        .env("BASE", base)
        .env("AH", ah_bin())
        .env("AGENT", agent)
        .env("AFTER", base.join("after.txt"))
        .env_remove("IN_AGENT_SHELL")
        .reliable_output()
        .expect("run the staged launch")
}

/// Skip unless the staged cells' namespace can be built here.
macro_rules! require_unshare {
    () => {
        if let Err(reason) = unshare_available() {
            let reason = format!(
                "unprivileged user and mount namespaces are unavailable ({reason}); the cell \
                 stages its source and clone filesystems inside one. Runs on any Linux host \
                 with unprivileged user namespaces."
            );
            ci_skip_tracker::skip!(reason.as_str());
        }
    };
}

/// **A launch in a branch view refuses terminal injection.** The bound view
/// (`run_in_bound_view`, which `ah branch exec`, `ah branch enter`,
/// `ah session run` and a launch re-run in its branch share) allows
/// containers and installs the terminal rules alone
/// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §10). Staged on real
/// mounts as the nested-launch cell below is: `ah claude --no-sandbox` with
/// the branch's variables re-runs itself in the view, and the fake agent
/// there, and its child, cannot `TIOCSTI` or `TIOCLINUX` a pseudo-terminal of
/// their own, through the 64-bit entry point (upper half of the request set
/// included) or, on x86_64, the i386 and x32 ones, while `TIOCGWINSZ` and an
/// ordinary 32-bit call work (the view's filter holds the 32-bit
/// architectures, so a 32-bit program is not killed). Control:
/// the same probe unfiltered on the host. `pwd` is the original path, so the
/// agent did run in the view.
///
/// @tag ah-cli
/// @tag integration
#[cfg(target_os = "linux")]
#[test]
fn a_launch_in_a_branch_view_refuses_terminal_injection() -> anyhow::Result<()> {
    require_unshare!();
    let mut log = FailureLog::new(SUITE, "branch-view-terminal-injection");
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let probe = base.join("terminal_ioctl_probe.py");
    std::fs::write(&probe, terminal_probe::TERMINAL_IOCTL_PROBE)?;
    if !terminal_probe::I386_PROVEN {
        log.note("NOT PROVEN HERE: the i386 entry point (not an x86_64 machine)");
    }
    let control = unfiltered_terminal_probe(&mut log, &probe);
    if let Some(reason) = terminal_probe::inherited_filter(&control) {
        log.note(&reason);
        ci_skip_tracker::skip!(reason.as_str());
    }
    if terminal_probe::I386_PROVEN && !terminal_probe::i386_here(&control) {
        log.note("NOT PROVEN HERE: the i386 entry point (this kernel has no ia32 emulation)");
    }
    let python = which::which("python3").map_err(|e| anyhow::anyhow!("python3: {e}"))?;
    let observed = base.join("observed.txt");
    let agent = fake_agent(
        &base,
        &observed,
        &format!("{} {} < /dev/null", python.display(), probe.display()),
    );
    let out = staged_branch_launch(
        &base,
        &agent,
        r#"
cd "$ws/repo"
status=0
launch --non-interactive "probe the terminal" || status=$?
echo "ah_status=$status" > "$AFTER"
"#,
    );
    log.output("staged launch in the branch view", &out);
    let report = std::fs::read_to_string(&observed).unwrap_or_default();
    log.note(&format!("observed in the view:\n{report}"));
    let seen = terminal_probe::parse(&report);
    let after = observations(&base.join("after.txt"));
    anyhow::ensure!(
        after.get("ah_status").map(String::as_str) == Some("0"),
        "the staged launch failed ({after:?}); full log: {}",
        log.path().display()
    );
    let in_view = base.join("src/ws/repo");
    anyhow::ensure!(
        seen.get("pwd").map(PathBuf::from) == Some(in_view.clone()),
        "the agent must run in the view at {}, saw pwd={:?}; full log: {}",
        in_view.display(),
        seen.get("pwd"),
        log.path().display()
    );
    let failures = terminal_probe::failures(&control, &seen, terminal_probe::Arches::With32Bit);
    anyhow::ensure!(
        failures.is_empty(),
        "{}; full log: {}",
        failures.join("; "),
        log.path().display()
    );
    Ok(())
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
    require_unshare!();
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

    let out = staged_branch_launch(
        &base,
        &agent,
        r#"
cd "$ws/repo"
status=0
launch --non-interactive "observe where you run" || status=$?
{
  echo "ah_status=$status"
  echo "source_head=$(git -C "$ws/repo" log -1 --format=%s)"
  echo "clone_head=$(git -C "$BASE/clone/ws/repo" log -1 --format=%s)"
  echo "in_source=$(test -e "$ws/repo/written-by-agent" && echo yes || echo no)"
  echo "in_clone=$(test -e "$BASE/clone/ws/repo/written-by-agent" && echo yes || echo no)"
  echo "host_state_write=$(cat "$BASE/src/state/written-by-agent" 2>&1)"
} > "$AFTER"
"#,
    );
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

/// **A relative `--cwd` still runs in the branch.**
///
/// `self.cwd` was never made absolute, so the launch compared a relative path
/// with the absolute branch path, did not recognise the branch, and prepared a
/// workspace of its own; and the re-run inside the view, which starts at the
/// repository path, would have resolved the same relative `--cwd` to
/// `repo/repo`. Launched from the workspace directory with `--cwd repo`, the
/// agent must run exactly as with an absolute one.
///
/// @tag ah-cli
/// @tag integration
#[test]
fn a_relative_cwd_launch_outside_the_branch_view_runs_in_the_branch() -> anyhow::Result<()> {
    require_unshare!();
    let mut log = FailureLog::new(SUITE, "relative-cwd-enters-branch-view");
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let observed = base.join("observed.txt");
    let agent = fake_agent(
        &base,
        &observed,
        r#"echo "head=$(git log -1 --format=%s 2>&1)"
echo agent > written-by-agent"#,
    );
    let out = staged_branch_launch(
        &base,
        &agent,
        r#"
cd "$ws"
status=0
launch --cwd repo --non-interactive "observe where you run" || status=$?
{
  echo "ah_status=$status"
  echo "in_source=$(test -e "$ws/repo/written-by-agent" && echo yes || echo no)"
  echo "in_clone=$(test -e "$BASE/clone/ws/repo/written-by-agent" && echo yes || echo no)"
} > "$AFTER"
"#,
    );
    log.output("staged launch with a relative --cwd", &out);
    let seen = observations(&observed);
    let host = observations(&base.join("after.txt"));
    assert!(
        out.status.success() && host.get("ah_status").map(String::as_str) == Some("0"),
        "the launch with a relative --cwd failed (observed={seen:?}, after={host:?}):\n{}",
        stderr_of(&out)
    );
    assert_eq!(
        seen.get("pwd").map(PathBuf::from),
        Some(base.join("src/ws/repo")),
        "the agent runs at the original repository path ({seen:?})"
    );
    assert_eq!(
        seen.get("head").map(String::as_str),
        Some("clone-only"),
        "the agent runs in the branch, not the source ({seen:?})"
    );
    assert_eq!(
        host.get("in_clone").map(String::as_str),
        Some("yes"),
        "{host:?}"
    );
    assert_eq!(
        host.get("in_source").map(String::as_str),
        Some("no"),
        "{host:?}"
    );
    Ok(())
}

/// **A `SIGTERM` to the launcher reaches the agent, and the launcher outlives
/// it.**
///
/// A launch in a branch view is two processes: the launcher callers know (a
/// daemon stopping the session signals that PID) and its re-run inside the
/// view. Nothing passed the signal on: the launcher died with the default
/// action — skipping the removal of a clone it prepared — and the agent kept
/// running. The fake agent traps `SIGTERM`; the launcher must pass the signal
/// on and exit with the agent's status after it.
///
/// Interactive mode, where the launcher `exec`s the agent: with
/// `--non-interactive` it `exec`s a stdin wrapper (`sh -c '… trap … TERM; "$@"
/// < prompt'`) whose trap swallows `SIGTERM` without passing it on — with or
/// without a branch view (filed separately).
///
/// @tag ah-cli
/// @tag integration
#[test]
fn a_sigterm_to_the_launcher_reaches_the_agent_in_the_branch_view() -> anyhow::Result<()> {
    require_unshare!();
    let mut log = FailureLog::new(SUITE, "sigterm-reaches-agent-in-view");
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let observed = base.join("observed.txt");
    let agent = fake_agent(
        &base,
        &observed,
        r#"trap 'echo "term=received" >> "$BASE/agent-events"; exit 7' TERM
echo started > "$BASE/agent-started"
sleep 20 &
wait"#,
    );
    let out = staged_branch_launch(
        &base,
        &agent,
        r#"
cd "$ws/repo"
launch_in_background "observe where you run" </dev/null
pid=$!
i=0
while [ ! -e "$BASE/agent-started" ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done
kill -TERM "$pid"
status=0
wait "$pid" || status=$?
{
  echo "agent_started=$(test -e "$BASE/agent-started" && echo yes || echo no)"
  echo "ah_status=$status"
  echo "agent_events=$(cat "$BASE/agent-events" 2>/dev/null | tr '\n' ' ')"
} > "$AFTER"
"#,
    );
    log.output("SIGTERM to the launcher", &out);
    let host = observations(&base.join("after.txt"));
    assert_eq!(
        host.get("agent_started").map(String::as_str),
        Some("yes"),
        "the agent never started ({host:?}):\n{}",
        stderr_of(&out)
    );
    assert_eq!(
        host.get("agent_events").map(|v| v.trim()),
        Some("term=received"),
        "the SIGTERM sent to the launcher must reach the agent ({host:?})"
    );
    assert_eq!(
        host.get("ah_status").map(String::as_str),
        Some("7"),
        "the launcher waits for the agent and exits with its status, instead of dying of the \
         signal first (143) ({host:?})"
    );
    Ok(())
}

/// **A launcher killed outright does not leave its agent running in the
/// branch.**
///
/// `SIGKILL` cannot be passed on, and the launcher it kills is the process
/// whose death lets the resource reaper reclaim an ephemeral clone. The
/// re-run inside the view is armed to die with it (`PR_SET_PDEATHSIG`), so
/// nothing keeps working in a clone that is about to disappear.
///
/// @tag ah-cli
/// @tag integration
#[test]
fn a_killed_launcher_takes_its_agent_in_the_branch_view_with_it() -> anyhow::Result<()> {
    require_unshare!();
    let mut log = FailureLog::new(SUITE, "sigkill-takes-agent-in-view");
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let observed = base.join("observed.txt");
    let agent = fake_agent(
        &base,
        &observed,
        r#"echo $$ > "$BASE/agent-pid.tmp" && mv "$BASE/agent-pid.tmp" "$BASE/agent-pid"
sleep 20"#,
    );
    let out = staged_branch_launch(
        &base,
        &agent,
        r#"
cd "$ws/repo"
launch_in_background "observe where you run" </dev/null
pid=$!
i=0
while [ ! -e "$BASE/agent-pid" ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done
agent=$(cat "$BASE/agent-pid" 2>/dev/null || echo none)
kill -KILL "$pid"
wait "$pid" || true
# Alive means running: a killed agent may stay a zombie until whichever init
# it was reparented to reaps it, and `kill -0` succeeds on a zombie.
running() {
  state=$(sed -n 's/^State:[[:space:]]*\([A-Z]\).*/\1/p' "/proc/$1/status" 2>/dev/null || true)
  [ -n "$state" ] && [ "$state" != Z ] && [ "$state" != X ]
}
i=0
while [ "$agent" != none ] && running "$agent" && [ $i -lt 50 ]; do sleep 0.1; i=$((i+1)); done
alive=no
if [ "$agent" != none ] && running "$agent"; then alive=yes; kill -KILL "$agent"; fi
{
  echo "agent_pid=$agent"
  echo "agent_alive_after_launcher_killed=$alive"
} > "$AFTER"
"#,
    );
    log.output("SIGKILL to the launcher", &out);
    let host = observations(&base.join("after.txt"));
    assert!(
        host.get("agent_pid").is_some_and(|pid| pid != "none"),
        "the agent never started ({host:?}):\n{}",
        stderr_of(&out)
    );
    assert_eq!(
        host.get("agent_alive_after_launcher_killed").map(String::as_str),
        Some("no"),
        "the agent must die with the launcher ({host:?})"
    );
    Ok(())
}

/// **When the agent's session ends, nothing it started is left holding the
/// branch view.**
///
/// A clone cannot be destroyed while any process still lives in the view's
/// mount namespace: on ZFS the launcher's teardown failed with "dataset is
/// busy" and the clone leaked. An agent's exit does not end its tree — this
/// one traps `SIGTERM` and exits, leaving its backgrounded `sleep` behind, as
/// a shell agent, an MCP server or a detached `git gc` does. When the launcher
/// returns, that process is gone and no process outside the host's mount
/// namespace still has the clone's filesystem mounted — exactly the condition
/// the destroy needs.
///
/// @tag ah-cli
/// @tag integration
#[test]
fn a_finished_launch_leaves_no_process_holding_the_branch_view() -> anyhow::Result<()> {
    require_unshare!();
    let mut log = FailureLog::new(SUITE, "finished-launch-leaves-no-view-holder");
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let observed = base.join("observed.txt");
    let agent = fake_agent(
        &base,
        &observed,
        r#"trap 'exit 7' TERM
sleep 30 &
echo $! > "$BASE/leftover-pid.tmp" && mv "$BASE/leftover-pid.tmp" "$BASE/leftover-pid"
wait"#,
    );
    let out = staged_branch_launch(
        &base,
        &agent,
        r#"
cd "$ws/repo"
launch_in_background "observe where you run" </dev/null
pid=$!
i=0
while [ ! -e "$BASE/leftover-pid" ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done
leftover=$(cat "$BASE/leftover-pid" 2>/dev/null || echo none)
kill -TERM "$pid"
status=0
wait "$pid" || status=$?
running() {
  state=$(sed -n 's/^State:[[:space:]]*\([A-Z]\).*/\1/p' "/proc/$1/status" 2>/dev/null || true)
  [ -n "$state" ] && [ "$state" != Z ] && [ "$state" != X ]
}
alive=no
if [ "$leftover" != none ] && running "$leftover"; then alive=yes; fi
# Every process, other than in this (the host's) mount namespace, that still
# has the clone's filesystem mounted — matched by its device number, which no
# other test's staged filesystem shares.
clone_dev=$(awk -v mp="$BASE/clone" '$5 == mp { print $3 }' /proc/self/mountinfo)
own_ns=$(readlink /proc/self/ns/mnt)
holders=
for proc in /proc/[0-9]*; do
  ns=$(readlink "$proc/ns/mnt" 2>/dev/null) || continue
  [ "$ns" = "$own_ns" ] && continue
  if awk -v dev="$clone_dev" '$3 == dev { found = 1 } END { exit !found }' "$proc/mountinfo" 2>/dev/null; then
    holders="$holders ${proc#/proc/}"
  fi
done
[ "$alive" = yes ] && kill -KILL "$leftover"
{
  echo "leftover_pid=$leftover"
  echo "ah_status=$status"
  echo "leftover_alive=$alive"
  echo "clone_dev=${clone_dev:-unknown}"
  echo "view_holders=${holders:-none}"
} > "$AFTER"
"#,
    );
    log.output("ah claude, SIGTERM, then the view's holders", &out);
    let host = observations(&base.join("after.txt"));
    assert!(
        host.get("leftover_pid").is_some_and(|pid| pid != "none"),
        "the agent never started ({host:?}):\n{}",
        stderr_of(&out)
    );
    assert_eq!(
        host.get("ah_status").map(String::as_str),
        Some("7"),
        "the launcher exits with the agent's status ({host:?}):\n{}",
        stderr_of(&out)
    );
    assert_eq!(
        host.get("leftover_alive").map(String::as_str),
        Some("no"),
        "the process the agent left behind is stopped with the session ({host:?})"
    );
    assert!(
        host.get("clone_dev").is_some_and(|dev| dev != "unknown"),
        "the clone's filesystem was found in the mount table ({host:?})"
    );
    assert_eq!(
        host.get("view_holders").map(String::as_str),
        Some("none"),
        "no process still holds the clone's filesystem ({host:?})"
    );
    Ok(())
}

/// **A second termination signal while the launcher stops what the agent left
/// behind hurries the stop; it does not abandon it.**
///
/// The launcher passes its termination signals on to the agent only while the
/// agent runs. Afterwards they were back to their default action, so a second
/// Ctrl-C or a supervisor's repeated `SIGTERM` during the leftovers' `SIGTERM`
/// grace killed the launcher (status 143). The process it was stopping lived
/// on, re-parented to `init`, holding the clone for good.
///
/// The leftover here traps `SIGTERM` and keeps running. The flag file it writes
/// from its trap is the synchronization: once it exists, the agent has exited
/// and the launcher is in the grace period. Only then is the second `SIGTERM`
/// sent.
///
/// @tag ah-cli
/// @tag integration
#[test]
fn a_second_sigterm_while_stopping_leftovers_does_not_abandon_them() -> anyhow::Result<()> {
    require_unshare!();
    let mut log = FailureLog::new(SUITE, "second-sigterm-while-stopping-leftovers");
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let observed = base.join("observed.txt");
    let agent = fake_agent(
        &base,
        &observed,
        r#"trap 'exit 7' TERM
sh -c 'trap "touch \"$BASE/leftover-termed\"" TERM
echo $$ > "$BASE/leftover-pid.tmp" && mv "$BASE/leftover-pid.tmp" "$BASE/leftover-pid"
while :; do sleep 0.1; done' &
wait"#,
    );
    let out = staged_branch_launch(
        &base,
        &agent,
        r#"
cd "$ws/repo"
launch_in_background "observe where you run" </dev/null
pid=$!
i=0
while [ ! -e "$BASE/leftover-pid" ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done
leftover=$(cat "$BASE/leftover-pid" 2>/dev/null || echo none)
kill -TERM "$pid"
# The leftover's trap ran: the launcher has started stopping it.
i=0
while [ ! -e "$BASE/leftover-termed" ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done
termed=no
[ -e "$BASE/leftover-termed" ] && termed=yes
kill -TERM "$pid" 2>/dev/null || true
status=0
wait "$pid" || status=$?
running() {
  state=$(sed -n 's/^State:[[:space:]]*\([A-Z]\).*/\1/p' "/proc/$1/status" 2>/dev/null || true)
  [ -n "$state" ] && [ "$state" != Z ] && [ "$state" != X ]
}
alive=no
if [ "$leftover" != none ] && running "$leftover"; then alive=yes; kill -KILL "$leftover"; fi
{
  echo "leftover_pid=$leftover"
  echo "leftover_termed=$termed"
  echo "ah_status=$status"
  echo "leftover_alive=$alive"
} > "$AFTER"
"#,
    );
    log.output(
        "ah claude, SIGTERM, SIGTERM again while stopping leftovers",
        &out,
    );
    let host = observations(&base.join("after.txt"));
    assert!(
        host.get("leftover_pid").is_some_and(|pid| pid != "none"),
        "the agent never started ({host:?}):\n{}",
        stderr_of(&out)
    );
    assert_eq!(
        host.get("leftover_termed").map(String::as_str),
        Some("yes"),
        "the launcher started stopping the leftover ({host:?}):\n{}",
        stderr_of(&out)
    );
    assert_eq!(
        host.get("ah_status").map(String::as_str),
        Some("7"),
        "the second SIGTERM does not kill the launcher; it exits with the agent's status \
         ({host:?}):\n{}",
        stderr_of(&out)
    );
    assert_eq!(
        host.get("leftover_alive").map(String::as_str),
        Some("no"),
        "the leftover is still stopped ({host:?})"
    );
    Ok(())
}

/// **An agent's first login inside a branch writes its tokens where the host
/// reads them.**
///
/// The view carries the agent's configuration and credential directories
/// across its bind — but only directories that exist. In a home inside the
/// branched dataset with no `~/.claude` yet, the agent's first write there
/// went into the clone and was lost with the branch. The launcher now creates
/// the directory on the host before it builds the view.
///
/// @tag ah-cli
/// @tag integration
#[test]
fn a_first_login_inside_a_branch_view_writes_to_the_host_home() -> anyhow::Result<()> {
    require_unshare!();
    let mut log = FailureLog::new(SUITE, "first-login-in-view-writes-host");
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let observed = base.join("observed.txt");
    let agent = fake_agent(
        &base,
        &observed,
        r#"mkdir -p "$_AH_TEST_HOME/.claude" && echo first-login > "$_AH_TEST_HOME/.claude/.credentials.json""#,
    );
    let out = staged_branch_launch(
        &base,
        &agent,
        r#"
cd "$ws/repo"
status=0
_AH_TEST_HOME="$BASE/src/home" launch --non-interactive "observe where you run" || status=$?
{
  echo "ah_status=$status"
  echo "host_token=$(cat "$BASE/src/home/.claude/.credentials.json" 2>&1)"
  echo "clone_token=$(test -e "$BASE/clone/home/.claude/.credentials.json" && echo present || echo absent)"
} > "$AFTER"
"#,
    );
    log.output("first login inside the view", &out);
    let host = observations(&base.join("after.txt"));
    assert_eq!(
        host.get("ah_status").map(String::as_str),
        Some("0"),
        "the launch failed ({host:?}):\n{}",
        stderr_of(&out)
    );
    assert_eq!(
        host.get("host_token").map(String::as_str),
        Some("first-login"),
        "the agent's first credential write must reach the host home ({host:?})"
    );
    assert_eq!(
        host.get("clone_token").map(String::as_str),
        Some("absent"),
        "and must not be stranded in the clone ({host:?})"
    );
    Ok(())
}

/// **A branch claimed only by name is not trusted.**
///
/// `AH_BRANCH_PATH=<dir>` alone — what a hand-written environment, a hook or
/// an older launcher passes on — used to count as "inside the branch", so the
/// launch skipped workspace preparation and ran wherever the variable
/// pointed: on the source tree, with snapshots disabled. A branch at its
/// provider path is confirmed by the fingerprint its launcher exports
/// (`AH_BRANCH_EXEC_INODE`); without it the launch refuses, with it the agent
/// runs in place.
///
/// @tag ah-cli
/// @tag integration
#[test]
fn a_branch_claimed_only_by_name_is_refused_and_a_fingerprinted_one_runs() {
    let mut log = FailureLog::new(SUITE, "name-only-branch-claim");
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let repo = base.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let observed = base.join("observed.txt");
    let agent = fake_agent(&base, &observed, "true");
    let launch = |fingerprint: Option<&str>| {
        let mut command = ah();
        command
            .args([
                "claude",
                "--no-record",
                "--no-sandbox",
                "--non-interactive",
                "observe where you run",
            ])
            .current_dir(&repo)
            .env("AH_BRANCH_ID", "name-only-probe")
            .env("AH_BRANCH_PATH", &repo)
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_CLAUDE_BINARY", &agent)
            .env("AH_SOCKET_DIR", &base)
            .env_remove("IN_AGENT_SHELL");
        if let Some(fingerprint) = fingerprint {
            command.env("AH_BRANCH_EXEC_INODE", fingerprint);
        }
        command.reliable_output().expect("run ah claude")
    };

    let refused = launch(None);
    log.output("name-only claim", &refused);
    assert!(
        !observed.exists(),
        "the agent must not start on a branch claimed only by name; it observed {:?}",
        std::fs::read_to_string(&observed)
    );
    assert!(!refused.status.success(), "the launch must fail");
    let stderr = stderr_of(&refused);
    assert!(
        stderr.contains("refusing to launch in branch name-only-probe")
            && stderr.contains("AH_BRANCH_EXEC_INODE"),
        "the refusal names the branch and the missing fingerprint:\n{stderr}"
    );

    let fingerprint = dir_identity(&repo);
    let accepted = launch(Some(&fingerprint));
    log.output("fingerprinted claim", &accepted);
    assert!(
        accepted.status.success(),
        "a fingerprinted branch runs:\n{}",
        stderr_of(&accepted)
    );
    assert_eq!(
        observations(&observed).get("pwd").map(PathBuf::from),
        Some(repo),
        "in place, in the branch's working copy"
    );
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
        .reliable_output()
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

/// `ah branch create --fs-snapshots zfs --working-copy cow-overlay` of `cwd`:
/// the clone's path and the branch id, which is registered with `teardown`
/// as soon as it is known, so the branch is deleted however the cell ends.
fn create_zfs_branch(
    cwd: &Path,
    name: &str,
    log: &mut FailureLog,
    teardown: &host_zfs_isolation::ZfsTestBranches,
) -> anyhow::Result<(PathBuf, String)> {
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
        .reliable_output()?;
    log.output("branch create zfs", &created);
    anyhow::ensure!(
        created.status.success(),
        "`ah branch create --fs-snapshots zfs` failed; the privileged ah-fs-snapshots-daemon \
         must be running (`just start-ah-fs-snapshots-daemon`):\n{}",
        stderr_of(&created)
    );
    let json = parse_json(&created);
    let branch_id = field(&json, "branch_id");
    teardown.register_branch(&branch_id);
    let exec_path = PathBuf::from(field(&json, "exec_path"));
    anyhow::ensure!(
        exec_path.starts_with("/tmp/ah-zfs-clones/"),
        "a cow-overlay ZFS branch must be a clone under /tmp/ah-zfs-clones, got {}",
        exec_path.display()
    );
    Ok((exec_path, branch_id))
}

/// The teardown of a ZFS cell that creates its branches itself (`ah branch
/// create`, registered with [`ZfsTestBranches::register_branch`]): they are
/// deleted with the same `ah branch delete` against the same daemon socket
/// (`XDG_RUNTIME_DIR`) as they were created with, and a delete that fails, or
/// a dataset of theirs that survives it, fails the cell instead of being left
/// on the shared test dataset
/// (issues/2026-12-06-zfs-test-suites-leave-their-branch-clones-and-snapshots-on-the-shared-test-dataset.org).
///
/// Capture it before the branch is created, and after whatever the cell must
/// outlive it, so it is dropped first. A branch the cell already deleted
/// itself is not a failure: the re-listing is what proves it is gone.
///
/// [`ZfsTestBranches::register_branch`]: host_zfs_isolation::ZfsTestBranches::register_branch
fn zfs_branch_teardown(label: &str, log: &FailureLog) -> host_zfs_isolation::ZfsTestBranches {
    let teardown = host_zfs_isolation::ZfsTestBranches::capture(label);
    teardown.set_hint(format!("see {}", log.path().display()));
    teardown.set_deleter(|id: &str| {
        let deleted = ah()
            .args(["branch", "delete", id])
            .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
            .reliable_output()
            .map_err(|error| format!("cannot run `ah branch delete {id}`: {error}"))?;
        let stderr = stderr_of(&deleted);
        if deleted.status.success() || stderr.contains("was already deleted") {
            return Ok(());
        }
        Err(format!(
            "`ah branch delete {id}` failed ({})\n--- stdout ---\n{}\n--- stderr ---\n{stderr}",
            deleted.status,
            stdout_of(&deleted)
        ))
    });
    teardown
}

/// The teardown of a ZFS cell whose launch prepares its own clone (`ah
/// claude --fs-snapshots zfs --working-copy cow-overlay`) and is meant to
/// remove it. The launch, not the cell, deletes that branch, so the deleter
/// does nothing; the cell registers the branch id its agent reported
/// (`branch_id` in [`fake_agent`]'s observations) once the launch has ended,
/// and the guard then fails the cell for, and destroys, whatever of that
/// clone the launch left on the shared test dataset — also when an assertion
/// failed first. Registered only after the launch ended: the clone cannot be
/// destroyed while the agent's view still holds it.
fn launch_clone_teardown(label: &str, log: &FailureLog) -> host_zfs_isolation::ZfsTestBranches {
    let teardown = host_zfs_isolation::ZfsTestBranches::capture(label);
    teardown.set_hint(format!("see {}", log.path().display()));
    teardown.set_deleter(|_id: &str| Ok(()));
    teardown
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
    let teardown = zfs_branch_teardown(
        "launcher_in_zfs_branch_runs_at_the_original_path_and_nested_sandbox_stays_in_the_clone",
        &log,
    );
    let (exec_path, branch_id) =
        create_zfs_branch(&repo, &unique_name("launcher-zfs"), &mut log, &teardown)?;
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
            &branch_id,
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
        .reliable_output()?;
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
        .env("AH_BRANCH_ID", &branch_id)
        .env("AH_BRANCH_PATH", &repo)
        .env("AH_BRANCH_EXEC_PATH", &exec_path)
        .reliable_output()?;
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
    teardown.finish();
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
    let daemon_socket = match reachable_daemon_socket() {
        Ok(socket) => socket,
        Err(reason) => ci_skip_tracker::skip!(reason.as_str()),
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
    // A writable path beside the repository, inside the same dataset: a
    // `--mount-rw` path persists to the host (Local-Sandboxing-on-Linux
    // §5.4.1), so the snapshot's dataset-wide bind must not cover it.
    let shared = workspace.join("shared-cache");
    std::fs::create_dir_all(&shared)?;
    let head_before = git().args(["rev-parse", "HEAD"]).current_dir(&member).reliable_output()?;

    let out = ah()
        .args([
            "sandbox",
            "--fs-snapshots",
            "zfs",
            "--mount-rw",
            shared.to_str().expect("utf-8 path"),
            "--",
            "sh",
            "-c",
            "git rev-parse --short HEAD && ls -d ../sibling && \
             git -c user.name=s -c user.email=s@example.invalid commit -q --allow-empty -m in-sandbox && \
             echo rw > ../shared-cache/rw-marker && echo snap > ../sibling/snapshot-marker",
        ])
        .current_dir(&member)
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &daemon_socket)
        .reliable_output()?;
    log.output("ah sandbox --fs-snapshots zfs", &out);
    assert!(
        out.status.success(),
        "git and the sibling must both work inside the sandbox:\n{}",
        stderr_of(&out)
    );
    let head_after = git().args(["rev-parse", "HEAD"]).current_dir(&member).reliable_output()?;
    assert_eq!(
        stdout_of(&head_before),
        stdout_of(&head_after),
        "ISOLATION: the sandbox's commit went to the snapshot's .repo, not the live one"
    );
    assert!(
        !workspace.join("sibling/snapshot-marker").exists(),
        "ISOLATION: a write beside the repository goes to the snapshot"
    );
    assert_eq!(
        std::fs::read_to_string(shared.join("rw-marker")).ok().as_deref(),
        Some("rw\n"),
        "a --mount-rw path persists to the host, even under the snapshot's dataset-wide bind"
    );
    Ok(())
}

/// **A `SIGTERM` to an agent launch that prepared its own ZFS clone stops the
/// agent and removes the clone.**
///
/// The launch re-runs itself inside the clone's view and removes the clone
/// when the re-run ends. A stop request reaches only the PID its caller knows
/// — this outer process — which used to die of the signal on the spot: the
/// agent kept running and the clone was left behind.
///
/// @tag ah-cli
/// @tag integration
/// @tag zfs
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn a_sigterm_to_a_launch_in_its_own_zfs_clone_stops_the_agent_and_removes_the_clone()
-> anyhow::Result<()> {
    let Some((dataset, repo, _repo_guard)) = zfs_test_repository("sigterm_zfs")? else {
        ci_skip_tracker::skip!(
            "no ZFS userland on this host (`zfs` is not on PATH), so the ZFS test dataset \
             cannot be provisioned. Runs with OpenZFS, the test dataset provisioned \
             (`just create-test-filesystems`) and the ah-fs-snapshots-daemon running."
        );
    };
    let daemon_socket = match reachable_daemon_socket() {
        Ok(socket) => socket,
        Err(reason) => ci_skip_tracker::skip!(reason.as_str()),
    };
    let mut log = FailureLog::new(SUITE, "sigterm-zfs-launch-cleanup");
    init_git_repo(&repo);
    let datasets_before = zfs_datasets_mentioning(&dataset)?;
    let teardown = launch_clone_teardown(
        "a_sigterm_to_a_launch_in_its_own_zfs_clone_stops_the_agent_and_removes_the_clone",
        &log,
    );

    let bin = TempDir::new()?;
    let observed = bin.path().join("observed.txt");
    let events = bin.path().join("events");
    let started = bin.path().join("started");
    let agent = fake_agent(
        bin.path(),
        &observed,
        &format!(
            r#"trap 'echo term >> "{events}"; exit 7' TERM
echo "cwd_id=$(stat -c %d:%i .)"
echo started > "{started}"
sleep 30 &
wait"#,
            events = events.display(),
            started = started.display()
        ),
    );
    let mut launcher = ah()
        .args([
            "claude",
            "--fs-snapshots",
            "zfs",
            "--working-copy",
            "cow-overlay",
            "--no-record",
            "--no-sandbox",
            "observe where you run",
        ])
        .current_dir(&repo)
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &daemon_socket)
        .env("AH_CLAUDE_BINARY", &agent)
        .env_remove("IN_AGENT_SHELL")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !started.exists() && std::time::Instant::now() < deadline {
        if launcher.try_wait()?.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let was_started = started.exists();
    if was_started {
        // SAFETY: plain kill(2) on our own child.
        unsafe { libc::kill(launcher.id() as i32, libc::SIGTERM) };
    }
    let out = launcher.reliable_wait_with_output()?;
    log.output("ah claude in its own ZFS clone, then SIGTERM", &out);
    let seen = observations(&observed);
    if let Some(branch_id) = seen.get("branch_id").filter(|id| !id.is_empty()) {
        teardown.register_branch(branch_id);
    }
    anyhow::ensure!(
        was_started,
        "the agent never started (observed {seen:?}):\n{}",
        stderr_of(&out)
    );
    assert_ne!(
        seen.get("cwd_id"),
        Some(&dir_identity(&repo)),
        "the agent ran in the clone, not the source ({seen:?})"
    );
    assert_eq!(
        std::fs::read_to_string(&events).ok().as_deref(),
        Some("term\n"),
        "the SIGTERM sent to the launcher reaches the agent"
    );
    assert_eq!(
        out.status.code(),
        Some(7),
        "the launcher waits for the agent and exits with its status:\n{}",
        stderr_of(&out)
    );
    let mut leaked = zfs_datasets_mentioning(&dataset)?;
    leaked.retain(|name| !datasets_before.contains(name));
    assert!(
        leaked.is_empty(),
        "the clone the launch prepared must be removed after a SIGTERM: {leaked:?}"
    );
    Ok(())
}

/// The ah-fs-snapshots-daemon socket this test process resolves, if a daemon
/// answers on it.
///
/// In dev mode the socket is scoped to the git worktree of the *current
/// directory*. A child started inside a per-test repository would resolve a
/// socket named after that repository, which no daemon serves, so cells that
/// launch `ah` from such a directory pass this path in
/// `AH_FS_SNAPSHOTS_DAEMON_SOCKET`. It is resolved from the test's own
/// directory — the checkout the daemon was started for — exactly as the cells
/// that run `ah` with `--cwd` resolve it.
fn reachable_daemon_socket() -> Result<PathBuf, String> {
    let socket = ah_domain_types::get_default_socket_path();
    match std::os::unix::net::UnixStream::connect(&socket) {
        Ok(_) => Ok(socket),
        Err(error) => Err(format!(
            "no ah-fs-snapshots-daemon is reachable at {} ({error}). Runs with OpenZFS, the \
             test dataset provisioned (`just create-test-filesystems`) and the daemon \
             running (`just start-ah-fs-snapshots-daemon`).",
            socket.display()
        )),
    }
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
    let out = Command::new("zfs")
        .args(["list", "-H", "-t", "all", "-o", "name"])
        .reliable_output()?;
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

// ---------------------------------------------------------------------------
// The session row of a recorder-wrapped launch that re-runs itself in a view
// ---------------------------------------------------------------------------
//
// An unrecorded launch under a bare `ah agent record` that reports to the local
// daemon registers its own session row and must settle it when its agent ends
// (`specs/CLI/server.md`, `ah agent start` → "Signals and exit status"). A
// launch presented in a path-preserving branch view re-runs itself inside the
// view and ends as the re-run did; the re-run finds the row already written
// and adopts nothing, so the launch outside the view must settle it. It did
// not: the row stayed `running` until the next daemon's startup sweep.
//
// Two shapes reach the re-run. A launch claiming a branch that is not the
// directory it runs in (`--branch`, or an inherited branch:
// `AgentStartArgs::enter_branch_view`) is staged without ZFS, in the same
// unprivileged user and mount namespace as the cells above, and runs on any
// Linux host with unprivileged user namespaces. A launch whose own isolated
// working copy is a fresh ZFS clone (`settle_launch_workspace`) needs the
// test dataset and the privileged ah-fs-snapshots-daemon.

/// The daemon state a recorder-wrapped launch here reports to: its own
/// `AH_HOME` (with `[inbox] default-priority = "high"`, so the row's level
/// says the launch registered it), daemon database, PID file, sockets and
/// tmux socket, on the host filesystem — outside the staged datasets, so the
/// row is read after the namespace is gone. The daemon the recorder starts is
/// stopped when this is dropped.
struct RecordedLaunchState {
    dir: PathBuf,
}

impl RecordedLaunchState {
    fn new(dir: &Path) -> Self {
        std::fs::create_dir_all(dir.join("sockets")).expect("create the launch's state");
        std::fs::write(
            dir.join("config.toml"),
            "[inbox]\ndefault-priority = \"high\"\n",
        )
        .expect("write the user configuration");
        Self {
            dir: dir.to_path_buf(),
        }
    }

    /// What every process of the launch is given (after [`insulate`]).
    fn apply(&self, command: &mut Command, session_id: &str) {
        command
            .env("AH_HOME", &self.dir)
            .env("HOME", &self.dir)
            .env("XDG_CONFIG_HOME", self.dir.join(".config"))
            .env("AH_DAEMON_DB_PATH", self.dir.join("daemon.sqlite"))
            .env("AH_DAEMON_PID_FILE", self.dir.join("server.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", self.dir.join("control.sock"))
            .env("AH_SOCKET_DIR", self.dir.join("sockets"))
            .env("TMUX_TEST_SOCKET", self.dir.join("tmux.sock"))
            .env("SESSION_ID", session_id)
            .env("TASK_MANAGER_SOCKET", self.task_manager_socket())
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_PRIORITY")
            .env_remove("AH_TMUX_SOCKET")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env_remove("IN_AGENT_SHELL");
    }

    /// The local daemon's task-manager socket, which the recorder reports to.
    fn task_manager_socket(&self) -> PathBuf {
        self.dir.join("sockets").join("task-manager.sock")
    }

    /// `(priority, status)` of `session_id`'s row, `None` without one.
    fn row(&self, session_id: &str) -> Option<(String, String)> {
        let path = self.dir.join("daemon.sqlite");
        if !path.exists() {
            return None;
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime for the database read");
        runtime.block_on(async {
            let database =
                ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                    .await
                    .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
            let tenant =
                match ah_local_db::SessionStore::tenant_id_for_session(database.pool(), session_id)
                    .await
                    .expect("read the session's tenant")
                {
                    Some(id) => ah_local_db::TenantContext::new(
                        ah_local_db::TenantId::new(&id).expect("a tenant id"),
                    ),
                    None => ah_local_db::TenantContext::default(),
                };
            ah_local_db::SessionStore::new(database.pool(), &tenant)
                .get(session_id)
                .await
                .expect("read the row")
                .map(|row| (row.priority.as_str().to_string(), row.status))
        })
    }

    /// The row once it is terminal: what a settled run reads. Panics when it
    /// is still live 30 s after the launch ended, with nothing left to settle
    /// it — the daemon that ran is still up, so no startup sweep would either.
    /// (Within the test runner's 60 s, so the panic, not a timeout, reports
    /// it.)
    fn terminal_row(&self, session_id: &str, log: &mut FailureLog) -> (String, String) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let read = self.row(session_id);
            if let Some((level, status)) = &read {
                if ["completed", "failed", "cancelled", "stopped", "interrupted"]
                    .contains(&status.as_str())
                {
                    log.note(&format!("row {session_id}: {read:?}"));
                    return (level.clone(), status.clone());
                }
            }
            if std::time::Instant::now() >= deadline {
                log.note(&format!("row {session_id} 30 s after the launch: {read:?}"));
                panic!(
                    "the row of session {session_id} is still {read:?} 30 s after the launch \
                     ended, with nothing left to settle it"
                );
            }
            // Waiting on nothing in particular: the launch has already ended.
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
}

impl RecordedLaunchState {
    /// The pid the daemon PID file names (above 1), live or not.
    fn pid_file_pid(&self) -> Option<libc::pid_t> {
        std::fs::read_to_string(self.dir.join("server.pid"))
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|pid_file| pid_file["pid"].as_i64())
            .and_then(|pid| libc::pid_t::try_from(pid).ok())
            .filter(|pid| *pid > 1)
    }

    /// The pid the daemon PID file names, when that process runs (exists and
    /// is not a zombie): the daemon this state's recorder started, unless one
    /// restarted since.
    fn daemon_pid(&self) -> Option<u32> {
        let pid = u32::try_from(self.pid_file_pid()?).ok()?;
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let state = stat[stat.rfind(')')? + 1..].split_whitespace().next()?;
        (state != "Z" && state != "X").then_some(pid)
    }
}

impl Drop for RecordedLaunchState {
    fn drop(&mut self) {
        if let Some(pid) = self.pid_file_pid() {
            // SAFETY: plain signals to the daemon this cell's recorder started.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::path::Path::new(&format!("/proc/{pid}")).exists()
                && std::time::Instant::now() < deadline
            {
                // Waiting on the daemon to exit.
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// A session id no other launch of this test binary uses.
fn recorded_session_id() -> String {
    format!(
        "{:08x}-0000-4000-8000-{:012x}",
        std::process::id(),
        nanos() & 0xffff_ffff_ffff
    )
}

/// The recorded launch staged in the branch view of [`STAGE_TWO_DATASETS`]:
/// `recorded_launch ARGS…` runs `ah agent record --session-id $SESSION_ID
/// --headless --task-manager-socket $TASK_MANAGER_SOCKET -- ah claude
/// --no-record --no-sandbox ARGS…` with the branch's variables set as
/// `ah <agent> --branch` exports them, from the source tree: the launch is
/// outside the view and re-runs itself inside it.
const STAGE_RECORDED_LAUNCH: &str = r#"
recorded_launch() {
  env AH_BRANCH_ID=nested-probe \
    AH_BRANCH_PATH="$ws/repo" \
    AH_BRANCH_EXEC_PATH="$BASE/clone/ws/repo" \
    AH_CLAUDE_BINARY="$AGENT" \
    "$AH" agent record --session-id "$SESSION_ID" --headless \
      --task-manager-socket "$TASK_MANAGER_SOCKET" -- \
      "$AH" claude --no-record --no-sandbox "$@"
}
"#;

/// [`staged_branch_launch`] as a command, with the recorded launch's state
/// and [`STAGE_RECORDED_LAUNCH`]; `scenario` runs after both.
fn staged_recorded_launch(
    base: &Path,
    agent: &Path,
    state: &RecordedLaunchState,
    session_id: &str,
    scenario: &str,
) -> Command {
    let mut command = Command::new("unshare");
    insulate(&mut command);
    state.apply(&mut command, session_id);
    command
        .args(["-Urm", "--propagation", "private", "sh", "-c"])
        .arg(format!(
            "{STAGE_TWO_DATASETS}\n{STAGE_RECORDED_LAUNCH}\n{scenario}"
        ))
        .env("BASE", base)
        .env("AH", ah_bin())
        .env("AGENT", agent)
        .env("AFTER", base.join("after.txt"));
    command
}

/// How a recorder-wrapped cell ends its agent once the agent runs in the
/// branch's working copy and its row has been read `running`.
#[derive(Clone, Copy, Debug)]
enum AgentEnding {
    /// The agent waits to be released (the cell creates its release file) and
    /// then exits with this code.
    Exits(i32),
    /// The agent traps `SIGTERM` and exits 7; the cell sends `SIGTERM` to the
    /// launch the recorder started.
    Sigterm,
}

impl AgentEnding {
    /// The agent's own exit code.
    fn agent_code(self) -> i32 {
        match self {
            Self::Exits(code) => code,
            Self::Sigterm => 7,
        }
    }

    /// The end of the fake agent's script: mark `started`, then wait for
    /// `release` (60 s at most, so a cell that never releases it cannot hang
    /// the agent) and exit, or wait for `SIGTERM`, note it in `events` and exit
    /// 7. Single-quoted paths: the cells' temporary directories hold no quote.
    fn agent_script(self, started: &Path, release: &Path, events: &Path) -> String {
        match self {
            Self::Exits(code) => format!(
                "echo started > '{started}'\n\
                 n=0\n\
                 while [ ! -e '{release}' ] && [ \"$n\" -lt 600 ]; do sleep 0.1; n=$((n + 1)); done\n\
                 exit {code}",
                started = started.display(),
                release = release.display(),
            ),
            Self::Sigterm => format!(
                "trap 'echo term=received >> \"{events}\"; exit 7' TERM\n\
                 echo started > '{started}'\n\
                 sleep 30 &\n\
                 wait",
                started = started.display(),
                events = events.display(),
            ),
        }
    }
}

/// The files through which a cell and its fake agent meet, in `dir`.
struct AgentSignals {
    /// Written by the agent once it runs.
    started: PathBuf,
    /// Created by the cell to let an [`AgentEnding::Exits`] agent exit.
    release: PathBuf,
    /// Where a [`AgentEnding::Sigterm`] agent notes each `SIGTERM`.
    events: PathBuf,
}

impl AgentSignals {
    fn new(dir: &Path) -> Self {
        Self {
            started: dir.join("agent-started"),
            release: dir.join("agent-release"),
            events: dir.join("agent-events"),
        }
    }
}

/// What a recorder-wrapped cell observed, from the agent running to the row
/// being terminal.
#[derive(Debug)]
struct RecordedRun {
    /// The row once the agent runs, before it is let end.
    row_while_running: Option<(String, String)>,
    /// The daemon process its PID file named then (alive).
    daemon_while_running: Option<u32>,
    /// The row once it is terminal.
    row: (String, String),
    /// The daemon process the PID file names once the row is terminal (alive).
    daemon_after: Option<u32>,
    /// The recorder's exit code.
    recorder_code: Option<i32>,
    /// The recorder's output.
    recorder_output: String,
    /// What a [`AgentEnding::Sigterm`] agent noted.
    agent_events: Option<String>,
}

impl RecordedRun {
    /// The run settled its row in [`expected_status`] at the configured `high`, and nothing
    /// else did: the daemon that ran while the agent did is the same live
    /// process once the row is terminal, and still the one its PID file names,
    /// so no daemon restart's startup sweep wrote the status. The recorder
    /// reports the agent's own code (`specs/CLI/server.md`, "The launch ends
    /// as its agent did": 0, or exit 1 after `Process exited with non-zero
    /// status: N`).
    fn assert_settled(&self, ending: AgentEnding, log: &FailureLog) {
        let status = expected_status(ending);
        assert_eq!(
            self.row_while_running,
            Some(("high".to_string(), "running".to_string())),
            "vacuity: the launch registered its row and the run had not ended; see {}",
            log.path().display()
        );
        let daemon = self.daemon_while_running.unwrap_or_else(|| {
            panic!(
                "vacuity: the recorder's daemon ran while the agent did; see {}",
                log.path().display()
            )
        });
        assert_eq!(
            self.row,
            ("high".to_string(), status.to_string()),
            "the run settles its row {status} at its level; see {}",
            log.path().display()
        );
        assert_eq!(
            self.daemon_after,
            Some(daemon),
            "the daemon that ran while the agent did still runs and is the one its PID file \
             names: no restart, so no startup sweep settled the row; see {}",
            log.path().display()
        );
        match ending.agent_code() {
            0 => assert_eq!(
                self.recorder_code,
                Some(0),
                "the recorder reports the agent's success; see {}",
                log.path().display()
            ),
            code => {
                assert_eq!(
                    self.recorder_code,
                    Some(1),
                    "the recorder reports the agent's failure; see {}",
                    log.path().display()
                );
                let reported = format!("Process exited with non-zero status: {code}");
                assert!(
                    self.recorder_output.contains(&reported),
                    "the recorder reports the agent's own code ({reported:?}): {}",
                    self.recorder_output
                );
            }
        }
        if let AgentEnding::Sigterm = ending {
            assert_eq!(
                self.agent_events.as_deref(),
                Some("term=received\n"),
                "the SIGTERM sent to the launch reaches the agent once"
            );
        }
    }
}

/// Wait (120 s at most) for the agent under `recorder` to mark `started`, or
/// for `recorder` to end first; whether it did.
fn await_agent(recorder: &mut std::process::Child, started: &Path) -> anyhow::Result<bool> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while !started.exists() && std::time::Instant::now() < deadline {
        if recorder.try_wait()?.is_some() {
            break;
        }
        // Waiting on the recorded launch to start its agent.
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Ok(started.exists())
}

/// What a cell read once its agent ran, before it let the agent end.
#[derive(Default)]
struct WhileRunning {
    /// The row.
    row: Option<(String, String)>,
    /// The live daemon its PID file named.
    daemon: Option<u32>,
    /// The launch sent `SIGTERM` ([`AgentEnding::Sigterm`] only).
    launch: Option<u32>,
}

/// With the agent running: read the row and the daemon, then end the agent as
/// `ending` says — create the release file, or `SIGTERM` the launch
/// `recorder` started (the `ah claude` run by its path; its re-run in the
/// view runs as `/proc/self/exe`).
fn observe_then_end(
    state: &RecordedLaunchState,
    session_id: &str,
    recorder: Option<u32>,
    ending: AgentEnding,
    signals: &AgentSignals,
    log: &mut FailureLog,
) -> anyhow::Result<WhileRunning> {
    let daemon = state.daemon_pid();
    let row = state.row(session_id);
    let launch = match ending {
        AgentEnding::Exits(_) => {
            std::fs::write(&signals.release, "go\n")?;
            None
        }
        AgentEnding::Sigterm => {
            let ah = ah_bin().to_string_lossy().into_owned();
            let launch = recorder.and_then(|recorder| {
                descendants(recorder).into_iter().find(|pid| {
                    let argv = argv_of(*pid);
                    argv.first() == Some(&ah) && argv.get(1).map(String::as_str) == Some("claude")
                })
            });
            if let Some(launch) = launch {
                // SAFETY: a plain signal to the launch this cell started.
                unsafe { libc::kill(launch as libc::pid_t, libc::SIGTERM) };
            }
            launch
        }
    };
    log.note(&format!(
        "recorder {recorder:?}, daemon {daemon:?}, row {row:?}, signalled launch {launch:?}"
    ));
    Ok(WhileRunning {
        row,
        daemon,
        launch,
    })
}

/// One recorder-wrapped launch from the staged source tree, ended as `ending`
/// says once its agent runs in the view, and what it left.
fn staged_recorded_run(test: &str, ending: AgentEnding) -> anyhow::Result<RecordedRun> {
    let mut log = FailureLog::new(SUITE, test);
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let state = RecordedLaunchState::new(&base.join("state"));
    let session_id = recorded_session_id();
    let signals = AgentSignals::new(&base);
    let agent = fake_agent(
        &base,
        &base.join("observed.txt"),
        &format!(
            "echo \"head=$(git log -1 --format=%s 2>/dev/null)\"\n{}",
            ending.agent_script(&signals.started, &signals.release, &signals.events)
        ),
    );
    let mut staged = staged_recorded_launch(
        &base,
        &agent,
        &state,
        &session_id,
        r#"
cd "$ws/repo"
recorded_launch "observe where you run" </dev/null >"$BASE/recorder.out" 2>&1 &
echo "$!" > "$BASE/recorder.pid"
status=0
wait "$!" || status=$?
echo "recorder_status=$status" > "$AFTER"
"#,
    )
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()?;
    let started = await_agent(&mut staged, &signals.started)?;
    let recorder: Option<u32> = std::fs::read_to_string(base.join("recorder.pid"))
        .ok()
        .and_then(|raw| raw.trim().parse().ok());
    let while_running = if started {
        observe_then_end(&state, &session_id, recorder, ending, &signals, &mut log)?
    } else {
        WhileRunning::default()
    };
    let out = staged.reliable_wait_with_output()?;
    log.output(
        &format!("recorder-wrapped launch in the staged view, ended by {ending:?}"),
        &out,
    );
    let recorder_output = std::fs::read_to_string(base.join("recorder.out")).unwrap_or_default();
    log.note(&format!(
        "recorder output:\n{recorder_output}\nagent observed:\n{}",
        std::fs::read_to_string(base.join("observed.txt")).unwrap_or_default()
    ));
    anyhow::ensure!(
        started && (while_running.launch.is_some() || matches!(ending, AgentEnding::Exits(_))),
        "vacuity: the agent started ({started}) under the recorded launch ({:?}); see {}",
        while_running.launch,
        log.path().display()
    );
    let host = observations(&base.join("after.txt"));
    let seen = observations(&base.join("observed.txt"));
    anyhow::ensure!(
        seen.get("head").map(String::as_str) == Some("clone-only"),
        "vacuity: the agent ran in the branch's clone, so the launch re-ran itself in the \
         view ({host:?}, {seen:?}); see {}",
        log.path().display()
    );
    let row = state.terminal_row(&session_id, &mut log);
    let daemon_after = state.daemon_pid();
    log.note(&format!(
        "daemon once the row is terminal: {daemon_after:?}"
    ));
    let run = RecordedRun {
        row_while_running: while_running.row,
        daemon_while_running: while_running.daemon,
        row,
        daemon_after,
        recorder_code: host.get("recorder_status").and_then(|code| code.parse().ok()),
        recorder_output,
        agent_events: std::fs::read_to_string(&signals.events).ok(),
    };
    run.assert_settled(ending, &log);
    Ok(run)
}

/// The status a recorded run ended as `ending` settles its row in.
fn expected_status(ending: AgentEnding) -> &'static str {
    match ending {
        AgentEnding::Exits(0) => "completed",
        // NI-M7 (2): a non-zero exit nobody stopped is a crash, a lost
        // execution.
        AgentEnding::Exits(_) => "interrupted",
        // NI-M7 (1): a `SIGTERM` is a reboot's or a logout's as far as the
        // launch can tell, a lost execution.
        AgentEnding::Sigterm => "interrupted",
    }
}

/// **A recorder-wrapped launch that re-runs itself inside a branch view
/// settles its row `completed` when its agent succeeds.**
///
/// `ah agent record --session-id <id> --task-manager-socket <the daemon's> --
/// ah claude --no-record`, from the source tree with the branch's variables
/// set: the launch registers the row (at the configured `high`), finds itself
/// outside the view and re-runs itself inside it
/// (`AgentStartArgs::enter_branch_view`); the re-run finds the row and adopts
/// nothing. Once the agent runs in the clone the row reads `running` and the
/// daemon's PID file names a live process; the agent then exits 0, the
/// recorder exits 0, and the row reads `completed` straight from the daemon
/// database while that same daemon process still runs (so no restart's
/// startup sweep wrote it). It used to stay `running`.
///
/// @tag inbox-prioritization
/// @tag integration
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn a_recorded_launch_rerun_in_a_branch_view_settles_completed() -> anyhow::Result<()> {
    require_unshare!();
    staged_recorded_run("recorded-view-rerun-completed", AgentEnding::Exits(0))?;
    Ok(())
}

/// The same with an agent that exits 3: nobody stopped it, so it crashed and
/// the row reads `interrupted` (NI-M7 (2)), the recorder reports
/// `Process exited with non-zero status: 3` and exits 1, and the daemon is
/// the same live process.
///
/// @tag inbox-prioritization
/// @tag integration
/// @spec specs/CLI/server.md#signals-and-exit-status
#[test]
fn a_recorded_launch_rerun_in_a_branch_view_settles_interrupted_on_a_non_zero_exit()
-> anyhow::Result<()> {
    require_unshare!();
    staged_recorded_run("recorded-view-rerun-non-zero", AgentEnding::Exits(3))?;
    Ok(())
}

/// The processes descending from `ancestor` (Linux `/proc`).
fn descendants(ancestor: u32) -> Vec<u32> {
    let parents: Vec<(u32, u32)> = std::fs::read_dir("/proc")
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
                .filter_map(|pid| {
                    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                    let parent = stat[stat.rfind(')')? + 1..].split_whitespace().nth(1)?;
                    Some((pid, parent.parse().ok()?))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut found = vec![ancestor];
    let mut at = 0;
    while at < found.len() {
        let parent = found[at];
        found.extend(parents.iter().filter(|(_, p)| *p == parent).map(|(pid, _)| *pid));
        at += 1;
    }
    found.remove(0);
    found
}

/// `pid`'s argument vector, empty once it is gone.
fn argv_of(pid: u32) -> Vec<String> {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|raw| {
            raw.split(|byte| *byte == 0)
                .filter(|arg| !arg.is_empty())
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// **A recorder-wrapped launch that re-runs itself inside a branch view and
/// is sent `SIGTERM` settles its row `interrupted`.**
///
/// The staged launch of [`a_recorded_launch_rerun_in_a_branch_view_settles_completed`],
/// with an agent that traps `SIGTERM` and exits 7. `SIGTERM` to the launch the
/// recorder started (the `ah claude` outside the view): the launch passes it
/// on to its re-run (the agent receives it once), ends with the agent's 7 (the
/// recorder reports `Process exited with non-zero status: 7` and exits 1),
/// and the row reads `interrupted` — the launch cannot tell that `SIGTERM`
/// from a reboot's or a logout's, so it is a lost execution
/// (`specs/Session-Activity-States.md` § How an execution ends, decision 1),
/// although the agent's own code does not say so — while the daemon that ran
/// is the same live process.
///
/// @tag inbox-prioritization
/// @tag integration
/// @spec specs/CLI/server.md#signals-and-exit-status
#[test]
fn a_recorded_launch_rerun_in_a_branch_view_settles_interrupted_on_sigterm() -> anyhow::Result<()> {
    require_unshare!();
    staged_recorded_run("recorded-view-rerun-sigterm", AgentEnding::Sigterm)?;
    Ok(())
}

/// One recorder-wrapped `ah claude` whose isolated working copy is a fresh
/// ZFS clone presented at the repository path — the launch re-runs itself in
/// the clone's view (`AgentStartArgs::settle_launch_workspace`) and removes
/// the clone afterwards — with `launch_args` selecting that working copy,
/// ended as `ending` says once its agent runs. Checks what it left
/// ([`RecordedRun::assert_settled`]) and that no dataset is left behind.
///
/// Skipped (`None`) unless this host has the ZFS test dataset and the
/// privileged ah-fs-snapshots-daemon (`just create-test-filesystems`,
/// `just start-ah-fs-snapshots-daemon`).
fn zfs_recorded_run(
    test: &str,
    launch_args: &[&str],
    ending: AgentEnding,
) -> anyhow::Result<Option<RecordedRun>> {
    let Some((dataset, repo, _repo_guard)) = zfs_test_repository(test)? else {
        return Ok(None);
    };
    let daemon_socket = match reachable_daemon_socket() {
        Ok(socket) => socket,
        Err(reason) => {
            eprintln!("skipping: {reason}");
            return Ok(None);
        }
    };
    let mut log = FailureLog::new(SUITE, test);
    init_git_repo(&repo);
    let datasets_before = zfs_datasets_mentioning(&dataset)?;
    let teardown = launch_clone_teardown(test, &log);
    let bin = TempDir::new()?;
    let state = RecordedLaunchState::new(&bin.path().join("state"));
    let session_id = recorded_session_id();
    let signals = AgentSignals::new(bin.path());
    let agent = fake_agent(
        bin.path(),
        &bin.path().join("observed.txt"),
        &ending.agent_script(&signals.started, &signals.release, &signals.events),
    );
    let mut command = ah();
    state.apply(&mut command, &session_id);
    command
        .args([
            "agent",
            "record",
            "--session-id",
            &session_id,
            "--headless",
            "--task-manager-socket",
            state.task_manager_socket().to_str().expect("UTF-8 socket path"),
            "--",
            ah_bin().to_str().expect("UTF-8 ah path"),
            "claude",
        ])
        .args(launch_args)
        .args(["--no-record", "--no-sandbox", "observe where you run"])
        .current_dir(&repo)
        .env("XDG_RUNTIME_DIR", xdg_runtime_dir())
        .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &daemon_socket)
        .env("AH_CLAUDE_BINARY", &agent)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut recorder = command.spawn()?;
    let started = await_agent(&mut recorder, &signals.started)?;
    let while_running = if started {
        observe_then_end(
            &state,
            &session_id,
            Some(recorder.id()),
            ending,
            &signals,
            &mut log,
        )?
    } else {
        WhileRunning::default()
    };
    let out = recorder.reliable_wait_with_output()?;
    log.output(
        &format!("recorder-wrapped launch in its own ZFS clone, ended by {ending:?}"),
        &out,
    );
    if let Some(branch_id) = observations(&bin.path().join("observed.txt"))
        .get("branch_id")
        .filter(|id| !id.is_empty())
    {
        teardown.register_branch(branch_id);
    }
    anyhow::ensure!(
        started && (while_running.launch.is_some() || matches!(ending, AgentEnding::Exits(_))),
        "vacuity: the agent started ({started}) under the recorded launch ({:?}); see {}",
        while_running.launch,
        log.path().display()
    );
    let row = state.terminal_row(&session_id, &mut log);
    let daemon_after = state.daemon_pid();
    log.note(&format!(
        "daemon once the row is terminal: {daemon_after:?}"
    ));
    let run = RecordedRun {
        row_while_running: while_running.row,
        daemon_while_running: while_running.daemon,
        row,
        daemon_after,
        recorder_code: out.status.code(),
        recorder_output: format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        agent_events: std::fs::read_to_string(&signals.events).ok(),
    };
    run.assert_settled(ending, &log);
    let mut leaked = zfs_datasets_mentioning(&dataset)?;
    leaked.retain(|name| !datasets_before.contains(name));
    assert!(
        leaked.is_empty(),
        "the clone the launch prepared is removed: {leaked:?}"
    );
    Ok(Some(run))
}

/// Skip a ZFS cell this host cannot run.
macro_rules! zfs_run_or_skip {
    ($run:expr) => {
        if $run?.is_none() {
            ci_skip_tracker::skip!(
                "needs the ZFS test dataset (`just create-test-filesystems`) and the \
                 privileged ah-fs-snapshots-daemon (`just start-ah-fs-snapshots-daemon`)"
            );
        }
    };
}

/// **A recorder-wrapped launch in its own ZFS clone settles its row
/// `completed`**: `ah agent record … -- ah claude --fs-snapshots zfs
/// --working-copy cow-overlay --no-record`, whose provider makes a clone the
/// launch re-runs itself in (`settle_launch_workspace`). Once the agent runs
/// the row reads `running` and the daemon's PID file names a live process;
/// the agent then exits 0, the recorder exits 0, and the row reads
/// `completed` while that same daemon process still runs. The row used to
/// stay `running`.
///
/// @tag inbox-prioritization
/// @tag integration
/// @tag zfs
/// @spec specs/CLI/server.md#signals-and-exit-status
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn a_recorded_launch_in_its_own_zfs_clone_settles_completed() -> anyhow::Result<()> {
    zfs_run_or_skip!(zfs_recorded_run(
        "recorded_zfs_completed",
        &["--fs-snapshots", "zfs", "--working-copy", "cow-overlay"],
        AgentEnding::Exits(0)
    ));
    Ok(())
}

/// The same with an agent that exits 3: `interrupted` (a crash, NI-M7 (2)),
/// the recorder reports the 3 and exits 1, and the daemon is the same live
/// process.
///
/// @tag inbox-prioritization
/// @tag integration
/// @tag zfs
/// @spec specs/CLI/server.md#signals-and-exit-status
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn a_recorded_launch_in_its_own_zfs_clone_settles_interrupted_on_a_non_zero_exit()
-> anyhow::Result<()> {
    zfs_run_or_skip!(zfs_recorded_run(
        "recorded_zfs_non_zero",
        &["--fs-snapshots", "zfs", "--working-copy", "cow-overlay"],
        AgentEnding::Exits(3)
    ));
    Ok(())
}

/// The same with an agent that traps `SIGTERM` and exits 7, and `SIGTERM` to
/// the launch the recorder started: the agent receives it once, the recorder
/// reports the 7 and exits 1, the row reads `interrupted` (NI-M7 (1)), and
/// the daemon is the same live process.
///
/// @tag inbox-prioritization
/// @tag integration
/// @tag zfs
/// @spec specs/CLI/server.md#signals-and-exit-status
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn a_recorded_launch_in_its_own_zfs_clone_settles_interrupted_on_sigterm() -> anyhow::Result<()> {
    zfs_run_or_skip!(zfs_recorded_run(
        "recorded_zfs_sigterm",
        &["--fs-snapshots", "zfs", "--working-copy", "cow-overlay"],
        AgentEnding::Sigterm
    ));
    Ok(())
}
