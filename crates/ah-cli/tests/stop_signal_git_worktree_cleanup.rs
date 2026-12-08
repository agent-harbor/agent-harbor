// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A stop signal does not leave the launch's Git worktree behind
//! (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Operational Notes",
//! `specs/FS-Snapshots/Git-Based-Snapshots.md` § "Cleanup",
//! `specs/Task-Resource-Management.md` § "Processes"), on the two paths of
//! `issues/2026-10-31-a-stop-signal-before-the-agent-spawns-or-in-a-delegated-scope-leaves-the-launchs-git-worktree.org`:
//!
//! 1. a signal that reaches `ah agent start` after it prepared its worktree
//!    and before it spawned its agent, when the launch handles its stop
//!    signals itself (it registered its own session row: an unrecorded launch
//!    under a recorder that reports to the local daemon);
//! 2. on Linux, a signal that reaches the delegated-scope supervisor of
//!    `ah sandbox` while the inner launcher's teardown takes longer than the
//!    supervisor used to allow before it killed the scope.
//!
//! Everything runs for real: this checkout's `ah`, `git`, a transient user
//! scope (`systemd-run --user`) for path 2. The agent of path 1 is a stand-in
//! `claude` that fails if it is ever reached. Two seams in `ah`, honoured by a
//! debug build only and inert without their variable, stand in for timing the
//! tests cannot control from outside (`docs/contributors/Designing-Automated-Tests.md`:
//! nothing of Agent Harbor is replaced, only a duration is):
//!
//! * `AH_TEST_HOLD_BEFORE_SPAWN_UNTIL` holds the launch inside the window
//!   between the worktree's preparation and the agent's spawn. Every launch
//!   has that window (its credentials, Extras, sandbox and desktop session
//!   are prepared in it), but in a test launch it lasts milliseconds, too
//!   short to land a signal in reliably. The launch marks the hold
//!   (`<path>.held`), so the test signals only once the launch is inside the
//!   window, and resumes when `<path>` appears (this test never creates it).
//! * `AH_TEST_WORKSPACE_CLEANUP_DELAY_MS` makes the inner `ah sandbox`'s
//!   workspace removal take that long, standing in for `git worktree remove
//!   --force` of a large checkout. Measured on the development host against
//!   the supervisor's former 250 ms grace, the removal of a 10 000-file
//!   checkout finished in time (225 ms after the signal) and that of a
//!   30 000-file one did not (281 ms; the worktree leaked): the threshold is
//!   the host's, so a checkout sized to cross it would be flaky where the
//!   seam is not.
//!
//! Scratch `HOME`, `AH_HOME`, caches, socket directory and repository; `TMUX`
//! unset; daemon auto-spawn refused (`AH_DAEMON_INPROC`), so no daemon is
//! ever started. Each test writes the launch's full output to a unique log
//! under `target/test-logs/stop_signal_git_worktree_cleanup/`, whose path and
//! size are printed on failure.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use ah_process_output::ReliableOutput;
use std::io::Write as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// How long the launch may take to reach the point the test signals it at
/// (a cold start, a sandbox's setup).
const START_BOUND: Duration = Duration::from_secs(90);
/// How long the launch may take to end after the signal. The delegated-scope
/// supervisor waits up to ten seconds for the inner launcher, which here
/// delays its cleanup by [`CLEANUP_DELAY`].
const END_BOUND: Duration = Duration::from_secs(30);
/// Well over the 250 ms the supervisor used to grant, well under the ten
/// seconds it grants now. Only path 2 (Linux) delays a cleanup; on macOS the
/// constant would otherwise be dead code, and the clippy hook treats warnings
/// as errors there.
#[cfg(target_os = "linux")]
const CLEANUP_DELAY: Duration = Duration::from_secs(2);

/// The scratch tree of one test: a repository with one commit, the cache
/// the launch keeps its worktree in, a home, and the log the launch's output
/// goes to.
struct Scratch {
    dir: tempfile::TempDir,
    log_path: PathBuf,
    log: std::fs::File,
}

impl Scratch {
    fn new(test: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("ah-stop-wt-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("scratch dir");
        for sub in ["home", "cache", "repo", "bin"] {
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
            .join("../../target/test-logs/stop_signal_git_worktree_cleanup");
        std::fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test}-{}.log", std::process::id()));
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

    /// `ah`, with this scratch tree as its whole world and nothing of the
    /// test runner's session (no tmux, no daemon, no recorder, no branch).
    fn ah(&self) -> Command {
        let mut command = Command::new(AH);
        command
            .current_dir(self.repo())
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
            "IN_AGENT_SHELL",
        ] {
            command.env_remove(name);
        }
        command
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

    /// Wait until `ready` holds, failing if the launch ends first or
    /// [`START_BOUND`] passes.
    fn wait_until(&mut self, child: &mut Child, what: &str, mut ready: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + START_BOUND;
        loop {
            if ready(self) {
                return;
            }
            if let Ok(Some(status)) = child.try_wait() {
                self.fail(format!("the launch ended ({status}) before {what}"));
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                self.fail(format!("{what} did not happen within {START_BOUND:?}"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Send `signal` to the launch and wait for it to end.
    fn stop(&mut self, child: &mut Child, signal: libc::c_int) -> ExitStatus {
        // SAFETY: the `ah` this test spawned and has not reaped.
        unsafe { libc::kill(child.id() as libc::pid_t, signal) };
        let deadline = Instant::now() + END_BOUND;
        loop {
            if let Some(status) = child.try_wait().expect("wait for ah") {
                self.note(format!("ah ended: {status}"));
                return status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                self.fail(format!(
                    "ah did not end within {END_BOUND:?} after signal {signal}"
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The launch ended by `signal`, as it did before, and its worktree is
    /// gone: nothing in the cache, only the main worktree registered.
    fn assert_stopped_without_its_worktree(&mut self, status: ExitStatus, signal: libc::c_int) {
        if status.signal() != Some(signal) {
            self.fail(format!(
                "the launch must end by signal {signal}, as it did before the worktree was \
                 removed on this path; it ended {status}"
            ));
        }
        let left = self.cached_worktrees();
        let registered = self.registered_worktrees();
        if !left.is_empty() || registered != 1 {
            self.fail(format!(
                "a launch stopped by signal {signal} must remove the Git worktree it prepared: \
                 left={left:?} registered_worktrees={registered}"
            ));
        }
    }
}

/// The status of the session row `session_id` in the scratch daemon database.
fn session_status(home: &Path, session_id: &str) -> Option<String> {
    let db = rusqlite::Connection::open(home.join("ah").join("daemon.sqlite")).ok()?;
    db.query_row(
        "SELECT status FROM sessions WHERE id = ?1",
        [session_id],
        |row| row.get::<_, String>(0),
    )
    .ok()
}

/// Path 1. `ah agent start` is pointed at the local daemon's task-manager
/// socket with a session id and no row (what a recorder reporting to the
/// daemon gives it), so it registers the row and handles its stop signals
/// itself from before the row exists; its worktree is prepared, and a
/// `SIGINT` arrives before its agent is spawned (the launch is held in that
/// window). The launch ends by the signal with the row settled `stopped`, as
/// before, and its worktree is removed.
///
/// @tag fs-snapshots
/// @tag integration
/// @spec specs/FS-Snapshots/FS-Snapshots-Overview.md#operational-notes
#[test]
fn a_stop_signal_before_spawn_removes_the_git_worktree() {
    stop_before_spawn(
        "a_stop_signal_before_spawn_removes_the_git_worktree",
        libc::SIGINT,
        "stopped",
    );
}

/// NI-M7 (1): the same launch, held in the same window, receives a
/// `SIGTERM` instead, as a reboot or a logout sends one. A launch cannot
/// tell that from any other `SIGTERM`, so it settles its row `interrupted`
/// (a lost execution, which the supervisor's recovery resumes), not
/// `stopped`; it still ends by the signal and removes its worktree. (A
/// deliberate stop keeps its `stopped` on the row: see
/// `crate::detach`'s `test_ni_m7_1_a_launchs_interrupted_keeps_an_operators_stop`.)
///
/// @tag session-lifecycle
/// @tag integration
/// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
#[test]
fn test_ni_m7_1_a_sigterm_before_spawn_interrupts_the_launchs_row() {
    stop_before_spawn(
        "test_ni_m7_1_a_sigterm_before_spawn_interrupts_the_launchs_row",
        libc::SIGTERM,
        "interrupted",
    );
}

/// Path 1 with `signal`, which must settle the launch's row as `expected`.
fn stop_before_spawn(test: &str, signal: libc::c_int, expected: &str) {
    let mut s = Scratch::new(test);
    let agent = s.dir.path().join("bin").join("claude");
    std::fs::write(
        &agent,
        "#!/bin/sh\n\
         if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
         echo 'the stand-in agent was spawned; the test should have stopped the launch first' >&2\n\
         exit 3\n",
    )
    .expect("stand-in agent");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    // The socket the launch compares its `--task-manager-socket` with is the
    // one it computes from `AH_SOCKET_DIR`, relocated when the directory is
    // too deep for a Unix socket path: compute it the same way.
    let socket_dir = s.dir.path().join("sock");
    std::fs::create_dir_all(&socket_dir).expect("socket dir");
    let socket =
        ah_core::task_manager_wire::portable_socket_path_in(&socket_dir, "task-manager.sock");
    let session_id = format!("stop-before-spawn-{signal}-{}", std::process::id());
    let release = s.dir.path().join("release-the-launch");
    let held = {
        let mut held = release.clone().into_os_string();
        held.push(".held");
        PathBuf::from(held)
    };
    let path = format!(
        "{}:{}",
        s.dir.path().join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut child = s
        .ah()
        .args([
            "agent",
            "start",
            "--no-sandbox",
            "--agent",
            "claude",
            "--fs-snapshots",
            "git",
            "--working-copy",
            "worktree",
            "--prompt",
            "test",
            "--non-interactive",
        ])
        .env("PATH", path)
        .env("AH_CLAUDE_BINARY", &agent)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_SOCKET_DIR", &socket_dir)
        .env("AH_TASK_MANAGER_SOCKET", &socket)
        .env("AH_SESSION_ID", &session_id)
        .env("AH_TEST_HOLD_BEFORE_SPAWN_UNTIL", &release)
        .spawn()
        .expect("spawn ah agent start");

    s.wait_until(&mut child, "the launch held before its spawn", |_| {
        held.exists()
    });
    let cached = s.cached_worktrees();
    let registered = s.registered_worktrees();
    s.note(format!(
        "held with cached={cached:?} registered={registered}"
    ));
    if cached.len() != 1 || registered != 2 {
        let _ = child.kill();
        let _ = child.wait();
        s.fail(format!(
            "the launch holds before its spawn without its worktree in place (cached={cached:?}, \
             registered={registered}); the test proves nothing"
        ));
    }

    let status = s.stop(&mut child, signal);
    let row = session_status(&s.home(), &session_id);
    s.note(format!("session row: {row:?}"));
    if row.as_deref() != Some(expected) {
        s.fail(format!(
            "the launch must have handled signal {signal} itself and settled its row \
             `{expected}` (the path under test); the row reads {row:?}"
        ));
    }
    s.assert_stopped_without_its_worktree(status, signal);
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

/// Path 2. `ah sandbox` relaunches itself into a delegated scope; the inner
/// launcher prepares the worktree and runs the command in it. Once the
/// command runs, the outer `ah` — the scope's supervisor — is sent
/// `SIGTERM`. It forwards the signal; the inner launcher stops its sandbox
/// and removes its worktree, which here takes [`CLEANUP_DELAY`], longer than
/// the 250 ms the supervisor used to wait before `SIGKILL`. The outer `ah`
/// ends by the signal, as before, and the worktree is removed.
///
/// Skipped — recorded by the skip tracker, with the reason — where no
/// transient user scope can be started.
///
/// @tag fs-snapshots
/// @tag integration
/// @spec specs/Task-Resource-Management.md
#[cfg(target_os = "linux")]
#[test]
fn a_stopped_delegated_scope_removes_the_inner_launchs_git_worktree() {
    if let Some(reason) = user_scope_unavailable() {
        ci_skip_tracker::skip_void!(
            format!(
                "no transient user scope can be started on this host, so `ah sandbox` cannot \
             relaunch itself into one: {reason}"
            )
            .as_str()
        );
    }
    let mut s = Scratch::new("a_stopped_delegated_scope_removes_the_inner_launchs_git_worktree");
    let mut child = s
        .ah()
        .args([
            "--fs-snapshots",
            "git",
            "sandbox",
            "--",
            "sh",
            "-c",
            "touch started; sleep 60",
        ])
        .env(
            "AH_TEST_WORKSPACE_CLEANUP_DELAY_MS",
            CLEANUP_DELAY.as_millis().to_string(),
        )
        .spawn()
        .expect("spawn ah sandbox");

    // The command runs in the worktree, so its marker appears there; from
    // then on the inner launcher forwards a stop signal to the sandbox and
    // survives it to run its teardown.
    s.wait_until(
        &mut child,
        "the sandboxed command started in the worktree",
        |s| s.cached_worktrees().iter().any(|worktree| worktree.join("started").exists()),
    );
    let registered = s.registered_worktrees();
    s.note(format!(
        "started with cached={:?} registered={registered}",
        s.cached_worktrees()
    ));
    if registered != 2 {
        let _ = child.kill();
        let _ = child.wait();
        s.fail(format!(
            "expected the worktree registered, got {registered} worktree(s)"
        ));
    }

    let status = s.stop(&mut child, libc::SIGTERM);
    s.assert_stopped_without_its_worktree(status, libc::SIGTERM);
}
