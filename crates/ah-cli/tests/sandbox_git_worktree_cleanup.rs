// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah sandbox` removes the Git worktree it prepared for itself on every exit
//! of the command (`specs/FS-Snapshots/Git-Based-Snapshots.md` § "Launch-owned
//! worktrees", `specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Operational
//! Notes"), the subject of
//! `issues/2026-10-31-ah-sandbox-leaves-its-git-worktree-on-an-early-error-and-after-every-macos-run.org`:
//! after a command that succeeded, after one that failed, and after a launch
//! that failed between the worktree's preparation and the sandbox's build.
//!
//! Everything runs for real: this checkout's `ah`, `git`, and on Linux the
//! transient user scope (`systemd-run --user`) `ah sandbox` relaunches itself
//! into. One seam in `ah`, honoured by a debug build only and inert without
//! its variable, stands in for the failure of the third run
//! (`docs/contributors/Designing-Automated-Tests.md`: nothing of Agent Harbor
//! is replaced, an error is injected where the launch's own would come from):
//!
//! * `AH_TEST_FAIL_AFTER_WORKSPACE_PREPARATION` fails the launch right after
//!   its workspace is prepared and before the platform's sandbox is built. The
//!   macOS and Windows launches have steps there that fail on their own (the
//!   session server, the launch outcome), which this host cannot run; the
//!   Linux launch has none a test can trip from outside — `directory_exposure`
//!   refuses only a granted source, which `ah sandbox` never grants, and
//!   `create_sandbox` only assembles a configuration. The seam returns the
//!   error such a step returns, at the point it returns it.
//!
//! On Linux the first two runs removed their worktree before the fix too;
//! they pin the macOS defect (the default macOS launcher `execv`ed over the
//! process that owned the worktree, so no run removed it), which this host
//! cannot run, and keep the Linux path honest.
//!
//! Scratch `HOME`, `AH_HOME`, caches and repository; `TMUX` unset; daemon
//! auto-spawn refused (`AH_DAEMON_INPROC`), so no daemon is ever started.
//! Each run writes the launch's full output to a unique log under
//! `target/test-logs/sandbox_git_worktree_cleanup/`, whose path and size are
//! printed on failure.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use ah_process_output::ReliableOutput;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// How long one `ah sandbox` run may take from start to exit (a cold start,
/// a sandbox's setup, the worktree's removal).
const RUN_BOUND: Duration = Duration::from_secs(120);

/// The scratch tree of one run: a repository with one commit, the cache the
/// launch keeps its worktree in, a home, and the log the launch's output goes
/// to.
struct Scratch {
    dir: tempfile::TempDir,
    log_path: PathBuf,
    log: std::fs::File,
}

impl Scratch {
    fn new(run: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("ah-sandbox-wt-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("scratch dir");
        for sub in ["home", "cache", "repo"] {
            std::fs::create_dir_all(dir.path().join(sub)).expect("scratch subdir");
        }
        let repo = dir.path().join("repo");
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=T",
                "-c",
                "user.email=test-user",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        ] {
            let status = Command::new("git").args(&args).current_dir(&repo).status().expect("git");
            assert!(status.success(), "git {args:?}");
        }
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox_git_worktree_cleanup");
        std::fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{run}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).expect("log file");
        Self { dir, log_path, log }
    }

    fn repo(&self) -> PathBuf {
        self.dir.path().join("repo")
    }

    fn cache(&self) -> PathBuf {
        self.dir.path().join("cache")
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn note(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.log, "{}", line.as_ref());
    }

    fn fail(&mut self, what: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", what.as_ref()));
        let size = std::fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{}\nfull log: {} ({size} bytes)",
            what.as_ref(),
            self.log_path.display()
        );
    }

    /// `ah --fs-snapshots git sandbox -- <command>`, with this scratch tree
    /// as its whole world and nothing of the test runner's session (no tmux,
    /// no daemon, no recorder, no branch).
    fn sandbox(&self, command: &[&str]) -> Command {
        let mut ah = Command::new(AH);
        ah.current_dir(self.repo())
            .args(["--fs-snapshots", "git", "sandbox", "--"])
            .args(command)
            .env("HOME", self.home())
            .env("AH_HOME", self.home().join("ah"))
            .env("AH_CACHE_HOME", self.cache())
            .env("XDG_CACHE_HOME", self.cache())
            .env("AH_DAEMON_INPROC", "1")
            // The sandbox-start orphan sweep ends *other* orphans of this
            // user; it is not this test's subject.
            .env("AH_LEAK_GC_ENABLED", "0")
            .env("RUST_LOG", "warn")
            .stdin(Stdio::null())
            .stdout(Stdio::from(self.log.try_clone().expect("log handle")))
            .stderr(Stdio::from(self.log.try_clone().expect("log handle")));
        for name in [
            "TMUX",
            "AH_LOG_FILE",
            "AH_API_BASE_URL",
            "AH_LAUNCH_SESSION_REGISTERED",
            "AH_TASK_MANAGER_SOCKET",
            "AH_SESSION_ID",
            "AH_SOCKET_DIR",
            "AH_DAEMON_DB_PATH",
            "AH_SANDBOX_VIA_DAEMON",
            "AH_INTERNAL_CGROUP_DELEGATED_SCOPE",
            "AH_RECORDER_IPC_SOCKET",
            "AH_NOTIFICATION_SOCKET",
            "AH_CMDTRACE_SOCKET",
            "AH_CMDTRACE_SESSION_SOCKET",
            "AH_CMDTRACE_PARENT_SOCKET",
            "AH_BRANCH_ID",
            "AH_BRANCH_PATH",
            "AH_PRIORITY",
            "AH_TEST_FAIL_AFTER_WORKSPACE_PREPARATION",
            "IN_AGENT_SHELL",
        ] {
            ah.env_remove(name);
        }
        ah
    }

    /// Run `ah` to its end, within [`RUN_BOUND`].
    fn run(&mut self, mut ah: Command) -> ExitStatus {
        let mut child = ah.spawn().expect("spawn ah sandbox");
        let deadline = Instant::now() + RUN_BOUND;
        loop {
            if let Some(status) = child.try_wait().expect("wait for ah") {
                self.note(format!("ah ended: {status}"));
                return status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                self.fail(format!("ah sandbox did not end within {RUN_BOUND:?}"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The worktrees the launch keeps in its cache.
    fn cached_worktrees(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.cache().join("ah").join("git-worktrees"))
            .map(|entries| {
                entries.filter_map(|entry| entry.ok().map(|entry| entry.path())).collect()
            })
            .unwrap_or_default()
    }

    /// How many worktrees the scratch repository has registered (the main
    /// one counts).
    fn registered_worktrees(&self) -> usize {
        let listed = Command::new("git")
            .args(["worktree", "list", "--porcelain"])
            .current_dir(self.repo())
            .reliable_output()
            .expect("git worktree list");
        String::from_utf8_lossy(&listed.stdout)
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count()
    }

    /// The run ended as `expected` says and left no worktree: nothing in
    /// the cache, only the main worktree registered.
    fn assert_ended_without_its_worktree(&mut self, run: &str, status: ExitStatus, expected: End) {
        let ended_as_expected = match expected {
            End::Success => status.success(),
            End::Failure => status.code().is_some_and(|code| code != 0),
        };
        if !ended_as_expected {
            self.fail(format!(
                "the {run} run must end in {expected:?} (the test proves nothing otherwise); \
                 it ended {status}"
            ));
        }
        let left = self.cached_worktrees();
        let registered = self.registered_worktrees();
        if !left.is_empty() || registered != 1 {
            self.fail(format!(
                "the {run} run must remove the Git worktree it prepared for itself: \
                 left={left:?} registered_worktrees={registered}"
            ));
        }
    }
}

/// How a run is expected to end: by the command's exit code, or by the
/// launch's own failure.
#[derive(Clone, Copy, Debug)]
enum End {
    Success,
    Failure,
}

/// Whether this host can run a transient user scope, which `ah sandbox`
/// relaunches itself into. Returns the reason it cannot.
#[cfg(target_os = "linux")]
fn user_scope_unavailable() -> Option<String> {
    let probe = Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", "--collect", "--", "true"])
        .stdin(Stdio::null())
        .reliable_output();
    match probe {
        Ok(output) if output.status.success() => None,
        Ok(output) => Some(format!(
            "`systemd-run --user --scope` failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Err(error) => Some(format!("`systemd-run` cannot be run: {error}")),
    }
}

#[cfg(target_os = "macos")]
fn user_scope_unavailable() -> Option<String> {
    None
}

/// Three `ah --fs-snapshots git sandbox` runs in a scratch repository, each
/// with a scratch cache: `-- true` (the command succeeds), `-- false` (it
/// fails), and one whose launch fails after the worktree is prepared and
/// before the sandbox is built. After each, the cache's `ah/git-worktrees`
/// is empty and `git worktree list` shows only the main worktree.
///
/// Skipped — recorded by the skip tracker, with the reason — where no
/// transient user scope can be started (Linux).
///
/// @tag fs-snapshots
/// @tag sandbox
/// @tag integration
/// @spec specs/FS-Snapshots/Git-Based-Snapshots.md#launch-owned-worktrees
#[test]
fn sandbox_run_removes_its_git_worktree_on_every_exit() {
    if let Some(reason) = user_scope_unavailable() {
        ci_skip_tracker::skip_void!(
            format!(
                "no transient user scope can be started on this host, so `ah sandbox` cannot \
                 relaunch itself into one: {reason}"
            )
            .as_str()
        );
    }

    // The command succeeded.
    let mut s = Scratch::new("true");
    let status = s.run(s.sandbox(&["true"]));
    s.assert_ended_without_its_worktree("`-- true`", status, End::Success);

    // The command failed.
    let mut s = Scratch::new("false");
    let status = s.run(s.sandbox(&["false"]));
    s.assert_ended_without_its_worktree("`-- false`", status, End::Failure);

    // The launch failed after preparing the worktree, before the sandbox was
    // built: the command never ran.
    let mut s = Scratch::new("failed-after-preparation");
    let mut ah = s.sandbox(&["sh", "-c", "touch ran; true"]);
    ah.env("AH_TEST_FAIL_AFTER_WORKSPACE_PREPARATION", "1");
    let status = s.run(ah);
    let ran = s.cached_worktrees().iter().any(|worktree| worktree.join("ran").exists())
        || s.repo().join("ran").exists();
    if ran {
        s.fail("the launch forced to fail after preparation ran its command anyway");
    }
    s.assert_ended_without_its_worktree("failed-after-preparation", status, End::Failure);
}
