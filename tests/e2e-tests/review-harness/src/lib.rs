// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for the review-harness end-to-end tests.
//!
//! The crate ships a [`fake-claude-reviewer`](../bin/fake_claude_reviewer.rs)
//! binary that mimics the on-disk behaviour Issue C and Issue G locked in:
//! the reviewer must commit its workspace edits AND write a schema-conformant
//! JSON report whose `fixes_applied[].path` list is a subset of the actual
//! `git diff <base>..HEAD` paths. The tests in
//! [`tests/review_gate_cells.rs`](../tests/review_gate_cells.rs) drive the
//! shim through the three documented outcomes:
//!
//! 1. **success** — edit, commit, write a passing report. `ah review` should
//!    archive the report, merge the temp branch into `ah-review/<run-id>`, and
//!    clean the workspace.
//! 2. **missing-commit** — edit but don't commit, write a report that claims
//!    the change anyway. `validateWorkspaceHasCommitForFixes` (`ah-lib/loops/review-gates.ts`) should
//!    reject the report and trigger a nudge via the gate.
//! 3. **hallucination** — write a report that claims a path the workspace
//!    diff doesn't touch. `validateWorkspaceChangedPathsForFixes` (`ah-lib/loops/review-gates.ts`) should
//!    reject the report and trigger a nudge via the gate.
//!
//! The tests pick up the shim path from `CARGO_BIN_EXE_fake-claude-reviewer`
//! and the workspace `ah` binary path from `AH_BIN` or the workspace's
//! `target/debug/ah`.

use std::path::PathBuf;

/// Driving a REAL `ah review` against a mocked LLM provider.
///
/// Shared by every test here that needs a real run rather than only the
/// scripted file-system effects `review_gate_cells.rs` drives directly.
pub mod review_run;

/// Locate the workspace's `ah` binary. Honours `AH_BIN` if set, falls back to
/// `<workspace>/target/debug/ah`.
pub fn ah_binary_path() -> PathBuf {
    if let Some(path) = std::env::var_os("AH_BIN") {
        let p = PathBuf::from(path);
        if p.exists() {
            return p;
        }
    }
    // `tests/e2e-tests/review-harness` → walk up 3 levels to the workspace root.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .ancestors()
        .nth(3)
        .expect("manifest dir should have at least 3 ancestors");
    // Honor CARGO_TARGET_DIR (relative values resolve against the workspace
    // root) so a relocated build directory is still found.
    let target_dir = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => {
            let path = PathBuf::from(dir);
            if path.is_absolute() {
                path
            } else {
                workspace_root.join(path)
            }
        }
        None => workspace_root.join("target"),
    };
    target_dir.join("debug").join("ah")
}

/// Behaviour the shim should adopt for a single invocation. Encoded into the
/// `FAKE_CLAUDE_BEHAVIOR` env var and parsed by the shim's `main`. The strings
/// are kept short and stable so writing a `.env`-style test fixture stays
/// trivial.
pub const BEHAVIOR_ENV: &str = "FAKE_CLAUDE_BEHAVIOR";

/// Per-reviewer overrides of [`BEHAVIOR_ENV`], as `<reviewer>=<outcome>;...`.
pub const BEHAVIOR_MAP_ENV: &str = "FAKE_CLAUDE_BEHAVIOR_MAP";

/// Directory the shim records what each invocation observed into, as
/// `<reviewer>.<pid>.json`.
pub const TRACE_DIR_ENV: &str = "FAKE_CLAUDE_TRACE_DIR";

/// How many reviewers must have started before any of them proceeds.
pub const RENDEZVOUS_ENV: &str = "FAKE_CLAUDE_RENDEZVOUS";

/// File the shim should read for the JSON report's `output_file` path. The
/// shim parses `--prompt-file`'s contents and locates the report path the
/// real reviewer harness already encodes there.
pub const REPORT_PATH_HINT_ENV: &str = "FAKE_CLAUDE_REPORT_PATH";

/// Constants identifying the three scripted outcomes.
pub mod behavior {
    /// Edit a file, `git add` + `git commit`, write a passing report whose
    /// `fixes_applied[].path` matches the edited file. End-to-end happy path.
    pub const SUCCESS: &str = "success";
    /// Edit a file but DO NOT commit; write a report that claims the change.
    /// `validateWorkspaceHasCommitForFixes` (`ah-lib/loops/review-gates.ts`) should reject this.
    pub const MISSING_COMMIT: &str = "missing-commit";
    /// Commit a real edit BUT write a report whose `fixes_applied[].path`
    /// claims a path the workspace diff doesn't touch.
    /// `validateWorkspaceChangedPathsForFixes` (`ah-lib/loops/review-gates.ts`) should reject this.
    pub const HALLUCINATION: &str = "hallucination";
    /// Exit 0 having written something that is not JSON. The only scripted
    /// outcome the schema gate rejects on EVERY execution shape, including the
    /// in-place single-reviewer run that is `ah review`'s default — where there
    /// is no isolated workspace and no `baseCommit`, so the commit and
    /// hallucination guards do not apply.
    pub const INVALID_REPORT: &str = "invalid-report";
    /// Commit `src/review_fix_<reviewer>.rs` — a path no sibling reviewer
    /// touches — and report it. Fixes from several reviewers merge cleanly.
    pub const COMMIT_FIX: &str = "commit-fix";
    /// `commit-fix`, committed on a detached HEAD: the reviewer's work is its
    /// HEAD, and the task branch its workspace was prepared with still names
    /// the base commit. Only collecting the reviewer's HEAD brings it home,
    /// even in a `worktree` that shares the caller's refs.
    pub const COMMIT_FIX_DETACHED: &str = "commit-fix-detached";
    /// Rewrite the fixture's existing `src/lib.rs` with content naming the
    /// reviewer, commit, and report it. Two such reviewers genuinely conflict.
    pub const CONFLICTING_FIX: &str = "conflicting-fix";
    /// Report `pass` with no fixes, committing nothing.
    pub const NO_FIX: &str = "no-fix";
    /// Exit unsuccessfully before writing a report.
    pub const REVIEWER_FAILURE: &str = "reviewer-failure";
}

/// A daemon namespace of a run's own.
///
/// `ah review changes|codebase` runs as a workflow task on the daemon, and the
/// daemon launches every reviewer — with the environment the daemon was started
/// with. A test that ran its reviews against a shared daemon would therefore
/// launch its scripted reviewer with whatever environment the FIRST test to
/// start that daemon had (its behaviour map, its trace directory, its agent
/// override), and every later case would be judged by another case's agents.
/// So each run gets a daemon of its own: every endpoint and state path the
/// daemon resolves is pointed inside `home`, the REST port is chosen by the
/// operating system, and the endpoint aliases a test runner may export (which
/// would name an already-running daemon) are removed. The daemon the run
/// auto-starts copies this environment, so it launches the run's reviewers
/// with exactly the run's environment.
///
/// Paths stay short on purpose: the control socket must fit `SUN_LEN`.
#[derive(Clone, Debug)]
pub struct PrivateDaemon {
    home: PathBuf,
}

/// Endpoint aliases that would point a run at a daemon it did not start.
pub const INHERITED_DAEMON_ENDPOINTS: &[&str] = &[
    "AH_ACP_TEST_INPROC_DAEMON",
    "AH_DAEMON_CLIENT_NO_AUTOSPAWN",
    "AH_DAEMON_INPROC",
    "AH_DAEMON_PAYLOAD_ROOT",
    "AH_DAEMON_SOCKET",
    "AH_DAEMON_URL",
    "AH_FLEET_URL",
    "AH_NOTIFICATION_SOCKET",
    "AH_RECORDER_IPC_SOCKET",
    "AH_RECORDER_SOCKET",
    "AH_REMOTE_SERVER",
    "AH_REST_BASE_URL",
    "AH_REST_BEARER",
    "AH_REST_TOKEN",
    "AH_RUNTIME_GC_ROOT",
    "AH_RUNTIME_ROOT",
    "AH_RUNTIME_ROOT_CHANNEL",
    "AH_RUNTIME_VERSION",
    "AH_SDK_BASE_URL",
    "AH_SDK_TOKEN",
    "AH_SERVER_PORT",
    "AH_TASK_ID",
    "AH_TASK_MANAGER_DIRECT_SOCKET",
    "AH_TASK_MANAGER_SOCKET",
    "AH_API_BASE_URL",
];

impl PrivateDaemon {
    /// The namespace rooted at `home` (the run's fenced `AH_HOME`).
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    /// Point `command` at this namespace's daemon, and at the `ah` binary the
    /// daemon must launch its sessions with.
    pub fn configure(&self, command: &mut std::process::Command, ah_binary: &std::path::Path) {
        for key in INHERITED_DAEMON_ENDPOINTS {
            command.env_remove(key);
        }
        let socket_dir = self.home.join("s");
        let _ = std::fs::create_dir_all(&socket_dir);
        command
            .env("AH_HOME", &self.home)
            .env("AH_DAEMON_PID_FILE", self.pid_file())
            .env("AH_DAEMON_CONTROL_SOCK", self.home.join("d.sock"))
            .env("AH_DAEMON_DB_PATH", self.home.join("daemon.sqlite"))
            .env("AH_SOCKET_DIR", &socket_dir)
            .env(
                "AH_TASK_MANAGER_PIPE",
                format!(
                    r"\\.\pipe\agent-harbor-task-manager-review-{}",
                    std::process::id()
                ),
            )
            .env("AH_WEBUI_PID_FILE", self.home.join("webui.pid"))
            .env("AH_LOG_FILE", self.home.join("daemon.log"))
            .env("AH_RECORDINGS_DIR", self.home.join("recordings"))
            .env("AH_REST_HOST", "127.0.0.1")
            .env("AH_REST_PORT", "0")
            .env("AH_BIN", ah_binary);
    }

    /// The namespace's root: the run's `AH_HOME`, under which the daemon keeps
    /// its database, its recordings and the agent homes it manages.
    pub fn home(&self) -> &std::path::Path {
        &self.home
    }

    /// Where the daemon records its pid.
    pub fn pid_file(&self) -> PathBuf {
        self.home.join("server.pid")
    }

    /// The daemon's log, for a failure message.
    pub fn log_file(&self) -> PathBuf {
        self.home.join("daemon.log")
    }

    /// Stop the daemon this namespace auto-started, if it did. Best effort:
    /// called from `Drop`, where there is nobody to report to.
    pub fn stop(&self) {
        let Ok(raw) = std::fs::read_to_string(self.pid_file()) else {
            return;
        };
        // The pid file is a JSON record (`{"pid": …, "version": …}`); an older
        // daemon wrote the bare number.
        let pid = serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|record| record.get("pid").and_then(serde_json::Value::as_u64))
            .and_then(|pid| u32::try_from(pid).ok())
            .or_else(|| raw.split_whitespace().next().and_then(|pid| pid.parse::<u32>().ok()));
        let Some(pid) = pid else {
            return;
        };
        #[cfg(unix)]
        {
            let _ = std::process::Command::new("kill")
                .arg(pid.to_string())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            for _ in 0..100 {
                let alive = std::process::Command::new("kill")
                    .args(["-0", &pid.to_string()])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .map(|status| status.success())
                    .unwrap_or(false);
                if !alive {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let _ = std::process::Command::new("kill").args(["-9", &pid.to_string()]).status();
        }
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .status();
        }
    }
}

/// A [`PrivateDaemon`] the run owns, stopped when it is dropped — so a run's
/// daemon never outlives the run, even when a case fails mid-way.
#[derive(Debug)]
pub struct OwnedDaemon(PrivateDaemon);

impl OwnedDaemon {
    /// The namespace rooted at `home`.
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self(PrivateDaemon::new(home))
    }

    /// The namespace.
    pub fn daemon(&self) -> &PrivateDaemon {
        &self.0
    }
}

impl Drop for OwnedDaemon {
    fn drop(&mut self) {
        self.0.stop();
    }
}
