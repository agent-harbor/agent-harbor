// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The foreground-launch harness the Live-Upgrades suites share
//! (`live_upgrades_m3.rs`, `live_upgrades_m4.rs`): a deterministic stand-in
//! agent pinned through the production `AH_CLAUDE_BINARY` seam, an isolated
//! `AH_HOME` and repository, the scripts a tmux pane runs, and the cleanup that
//! stops what a launch started. Each suite includes it with `#[path]`, next to
//! `failure_log.rs` and `private_tmux.rs` included as `failure_log` and
//! `private_tmux`.

#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::failure_log::FailureLog;
use super::private_tmux::{PrivateTmux, shell_quote};

/// What the stand-in agent prints before anyone attaches, so the screen
/// backlog has something to repaint.
pub const MARKER: &str = "LU-M3-AGENT-MARKER";

/// Variables of the test runner's own environment that would change where the
/// launch goes or what its agent's screen shows: the dev shell's cache
/// locations, an ambient branch context, an enclosing agent shell, and the
/// wrapper's interposer diagnostics.
pub const AMBIENT: &[&str] = &[
    "XDG_CACHE_HOME",
    "CARGO_HOME",
    "CARGO_TARGET_DIR",
    "RUSTUP_HOME",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "IN_AGENT_SHELL",
    // The test wrapper turns the hook library's debug output on
    // (`scripts/run-test-suite.sh`, `scripts/check-test-resource-guard.sh`).
    // Once the command-trace shim is built beside `ah`, the runner preloads it
    // into the agent's command tree, and a debug build prints a line per hooked
    // call of every process the stand-in agent runs onto the agent's screen,
    // which these tests read: the marker scrolls away. As in
    // `launch_with_every_account_at_its_limit.rs`.
    "STACKABLE_HOOKS_LOG",
    "AH_REMOTE_SERVER",
    "AH_REST_BASE_URL",
    "AH_API_BASE_URL",
    "AH_BRANCH_ID",
    "AH_BRANCH_PATH",
    "AH_BRANCH_EXEC_PATH",
    "AH_BRANCH_EXEC_INODE",
    "AH_SESSION_ID",
];

/// Every variable of the test process's environment that would change where a
/// launch goes, read at run time: the fixed [`AMBIENT`] names, plus every
/// `AH_*` variable whatever runner or agent session started the test. `TMUX` and
/// `TMUX_PANE` are left alone: the tmux server sets them on the pane, and the
/// viewer tags that pane through them.
pub fn inherited_ambient_names() -> Vec<String> {
    let mut names: Vec<String> = AMBIENT.iter().map(|name| name.to_string()).collect();
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else { continue };
        if name.starts_with("AH_") {
            names.push(name.to_string());
        }
    }
    names.sort();
    names.dedup();
    names
}

pub fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Everything one test's launch needs, all under one temporary root.
pub struct Fixture {
    pub _root: TempDir,
    pub ah_home: PathBuf,
    pub developer_home: PathBuf,
    pub repo: PathBuf,
    /// The stand-in agent's pid, written before it prints its marker.
    pub pid_file: PathBuf,
    /// The session id the agent learned from `AH_SESSION_ID`.
    pub session_file: PathBuf,
    pub size_file: PathBuf,
    pub agent: PathBuf,
    pub scripts: PathBuf,
}

impl Fixture {
    /// `agent_body` runs after the agent prints its marker. The marker and
    /// pid and session files are how the test observes the agent.
    pub fn new(agent_body: &str) -> Self {
        let root = TempDir::new().expect("temp root");
        let base = root.path().canonicalize().expect("canonical root");
        let ah_home = base.join("ah-home");
        let developer_home = base.join("developer-home");
        let repo = base.join("repo");
        let scripts = base.join("scripts");
        for dir in [&ah_home, &developer_home, &repo, &scripts] {
            std::fs::create_dir_all(dir).expect("create fixture dir");
        }
        std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
        init_git_repo(&repo);

        let pid_file = base.join("agent.pid");
        let session_file = base.join("agent.session");
        let size_file = base.join("agent.size");
        let agent_body = agent_body.replace("SIZE_FILE", &size_file.display().to_string()).replace(
            "FILLER_DONE",
            &scripts.join("filler-done").display().to_string(),
        );
        let agent = scripts.join("fake-claude");
        write_script(
            &agent,
            &format!(
                "if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
                 echo \"$$\" > '{pid}'\n\
                 echo \"$AH_SESSION_ID\" > '{session}'\n\
                 echo '{MARKER}'\n\
                 {agent_body}\n",
                pid = pid_file.display(),
                session = session_file.display(),
            ),
        );
        Self {
            _root: root,
            ah_home,
            developer_home,
            repo,
            pid_file,
            session_file,
            size_file,
            agent,
            scripts,
        }
    }

    /// Shell lines every script of this fixture starts with: the isolated
    /// environment, with the runner's ambient variables removed.
    ///
    /// Every `AH_*` variable the test process inherits is removed, not only the
    /// names in [`AMBIENT`]: the test wrapper exports daemon and socket paths
    /// (`AH_DAEMON_*`, `AH_SOCKET_DIR`, `AH_LOG_FILE`, …) and the markers of the
    /// agent session that ran it (`AH_SESSION_ID`, `AH_RECORDER_IPC_SOCKET`). A
    /// launch that inherits them talks to the wrong daemon and sockets, so the
    /// scripts set only what they need. `TMUX` is kept: the viewer tags its pane.
    pub fn env_prelude(&self) -> String {
        let mut lines = String::new();
        for name in inherited_ambient_names() {
            lines.push_str(&format!("unset {name}\n"));
        }
        for (name, value) in [
            ("HOME", self.developer_home.display().to_string()),
            ("AH_HOME", self.ah_home.display().to_string()),
            (
                "AH_CACHE_HOME",
                self.ah_home.join("cache").display().to_string(),
            ),
            ("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key".to_string()),
            ("AH_CLAUDE_BINARY", self.agent.display().to_string()),
            ("AH_LOG_LEVEL", "error".to_string()),
            // These tests are about the attach viewer, which is opt-in.
            ("AH_FOREGROUND_VIEWER", "1".to_string()),
        ] {
            lines.push_str(&format!("export {name}={}\n", shell_quote(&value)));
        }
        lines
    }

    /// The foreground launch, as `ai --ah-lite` runs it: `ah claude` with
    /// recording on, in this terminal.
    pub fn launch_script(&self) -> PathBuf {
        self.launch_script_with(&ah_bin(), "")
    }

    /// The foreground launch through the launcher `ah`, after the shell lines
    /// `extra` (exports the suite adds to the isolated environment).
    pub fn launch_script_with(&self, ah: &Path, extra: &str) -> PathBuf {
        let path = self.scripts.join("launch.sh");
        write_script(
            &path,
            &format!(
                "{prelude}{extra}cd {repo}\nexec {ah} claude --no-sandbox --working-copy in-place --cwd {repo}\n",
                prelude = self.env_prelude(),
                repo = shell_quote(&self.repo.display().to_string()),
                ah = shell_quote(&ah.display().to_string()),
            ),
        );
        path
    }

    /// `ah session attach <id>` as a viewer in its own pane.
    pub fn attach_script(&self, session_id: &str) -> PathBuf {
        self.attach_script_inner(session_id, None)
    }

    /// The same viewer, with `tui` as the program `Ctrl+^ F4` runs.
    pub fn attach_script_with_tui(&self, session_id: &str, tui: &Path) -> PathBuf {
        self.attach_script_inner(session_id, Some(tui))
    }

    pub fn attach_script_inner(&self, session_id: &str, tui: Option<&Path>) -> PathBuf {
        let tui_export = tui
            .map(|tui| {
                format!(
                    "export AH_ATTACH_TUI_COMMAND={}\n",
                    shell_quote(&tui.display().to_string())
                )
            })
            .unwrap_or_default();
        self.attach_script_with(&ah_bin(), session_id, &tui_export)
    }

    /// `ah session attach <id>` through the launcher `ah`, after the shell
    /// lines `extra`.
    pub fn attach_script_with(&self, ah: &Path, session_id: &str, extra: &str) -> PathBuf {
        let path = self.scripts.join("attach.sh");
        write_script(
            &path,
            &format!(
                "{prelude}{extra}exec {ah} session attach {id}\n",
                prelude = self.env_prelude(),
                ah = shell_quote(&ah.display().to_string()),
                id = shell_quote(session_id),
            ),
        );
        path
    }
}

/// A `#!/bin/sh` script with `body`, executable.
pub fn write_script(path: &Path, body: &str) {
    ah_test_process_tree::write_executable(path, format!("#!/bin/sh\n{body}"))
        .expect("write a script");
}

pub fn init_git_repo(path: &Path) {
    let run = |args: &[&str]| {
        let out = Command::new("git")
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
    run(&["init", "-q"]);
    run(&["config", "user.email", "test@example.invalid"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "commit.gpgsign", "false"]);
    std::fs::write(path.join("README.md"), "scratch\n").expect("write readme");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "init"]);
}

/// Run one `tmux` command on the private server and return its stdout.
pub fn tmux_out(tmux: &PrivateTmux, args: &[&str]) -> String {
    let out = tmux.command().args(args).reliable_output().expect("run tmux");
    assert!(
        out.status.success(),
        "tmux {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Open a window running `script` on the private server; returns its pane id.
/// The pane is detached (`-d`), so the window the test started is still the
/// current one and keeps the server alive when this pane is killed.
pub fn spawn_pane(tmux: &PrivateTmux, script: &Path) -> String {
    let command = format!("sh {}", shell_quote(&script.display().to_string()));
    tmux_out(
        tmux,
        &["new-window", "-d", "-P", "-F", "#{pane_id}", &command],
    )
}

/// Wait up to `timeout` for `done` to hold, polling every 200 ms.
pub fn wait_for(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if done() {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Whether `pid` is a live process that is not a zombie.
pub fn process_alive(pid: u32) -> bool {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    // The state field follows the parenthesised command name.
    let state = stat.rsplit(')').next().and_then(|rest| rest.split_whitespace().next());
    matches!(state, Some(s) if s != "Z" && s != "X")
}

pub fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Cleanup at the end of a test, however it ends: kill the stand-in agent and
/// stop the runner unit the launch started (named after the session), so a
/// failed assertion leaves neither a `sleep` loop nor a unit behind.
pub struct Cleanup<'a> {
    pub fixture: &'a Fixture,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        if let Some(pid) = read_trimmed(&self.fixture.pid_file).and_then(|s| s.parse::<u32>().ok())
        {
            let _ = Command::new("kill").arg("-KILL").arg(pid.to_string()).status();
        }
        if let Some(session) = read_trimmed(&self.fixture.session_file) {
            let _ = Command::new("systemctl")
                .args(["--user", "stop", "--quiet"])
                .arg(format!("ah-runner-{session}.service"))
                .status();
        }
    }
}

/// Start a foreground launch in `keep`, wait for the agent to run, and return
/// the launch's pane, the session id and the agent's pid.
pub fn start_launch(
    keep: &PrivateTmux,
    fixture: &Fixture,
    log: &mut FailureLog,
) -> (String, String, u32) {
    start_launch_script(keep, fixture, &fixture.launch_script(), log)
}

/// [`start_launch`] with the launch script `script` (one of the fixture's).
pub fn start_launch_script(
    keep: &PrivateTmux,
    fixture: &Fixture,
    script: &Path,
    log: &mut FailureLog,
) -> (String, String, u32) {
    let launch = spawn_pane(keep, script);
    // Keep the launch's window after it exits, so a failed launch's output can
    // still be read below.
    tmux_out(
        keep,
        &["set-option", "-w", "-t", &launch, "remain-on-exit", "on"],
    );
    let started = wait_for(Duration::from_secs(60), || {
        read_trimmed(&fixture.session_file).is_some() && read_trimmed(&fixture.pid_file).is_some()
    });
    if !started {
        // The launch's own words are the only evidence of why the agent did not
        // start; keep them in the log before the assertion fails.
        let output = tmux_out(
            keep,
            &["capture-pane", "-p", "-J", "-S", "-", "-t", &launch],
        );
        log.note(&format!("launch pane output:\n{output}"));
    }
    assert!(
        started,
        "the agent never started (see {})",
        log.path().display()
    );
    let session_id = read_trimmed(&fixture.session_file).expect("session id");
    let agent_pid: u32 = read_trimmed(&fixture.pid_file)
        .expect("agent pid")
        .parse()
        .expect("agent pid is a number");
    log.note(&format!("session {session_id}, agent pid {agent_pid}"));
    (launch, session_id, agent_pid)
}
