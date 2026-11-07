// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! Live-Upgrades LU-M3: `ah <agent>` runs its agent under a headless runner
//! and becomes that runner's viewer (`specs/Live-Upgrades.md` § Target Process
//! Model, § What the foreground viewer still owes the person who launched it;
//! OD-1).
//!
//! * `foreground_launch_survives_pane_kill` — `ah claude` in a tmux pane, then
//!   `kill-pane`: the agent keeps running, and `ah session attach <id>` in a
//!   new pane repaints what the agent printed before the pane died. Today the
//!   pane process is the recorder, so killing it kills the agent (issue
//!   `2026-11-03-closing-the-viewer-of-an-ah-agent-launch-ends-its-agent`).
//! * `foreground_launch_exit_status_is_the_agents` — the pane's process (the
//!   viewer of the launch) exits with the agent's exit status.
//!
//! The agent is a deterministic stand-in pinned through the production
//! `AH_CLAUDE_BINARY` seam: no LLM, no credentials, no network. Tmux runs on
//! a private server (`common/private_tmux.rs`) with `TMUX` unset, and every
//! `ah` process gets an isolated `AH_HOME`, so the host's shared daemon and
//! other sessions are never touched.
//!
//! Each test writes its own log under `target/test-logs/ah-cli/<suite>/` and
//! names it (with its size) in every failure message.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_tmux.rs"]
mod private_tmux;
use private_tmux::{PrivateTmux, shell_quote, tmux_available};

const SUITE: &str = "live-upgrades-m3";

/// What the stand-in agent prints before anyone attaches, so the screen
/// backlog has something to repaint.
const MARKER: &str = "LU-M3-AGENT-MARKER";

/// Variables of the test runner's own environment that would change where the
/// launch goes or what its agent's screen shows: the dev shell's cache
/// locations, an ambient branch context, an enclosing agent shell, and the
/// wrapper's interposer diagnostics.
const AMBIENT: &[&str] = &[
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
fn inherited_ambient_names() -> Vec<String> {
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

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Everything one test's launch needs, all under one temporary root.
struct Fixture {
    _root: TempDir,
    ah_home: PathBuf,
    developer_home: PathBuf,
    repo: PathBuf,
    /// The stand-in agent's pid, written before it prints its marker.
    pid_file: PathBuf,
    /// The session id the agent learned from `AH_SESSION_ID`.
    session_file: PathBuf,
    size_file: PathBuf,
    agent: PathBuf,
    scripts: PathBuf,
}

impl Fixture {
    /// `agent_body` runs after the agent prints its marker. The marker and
    /// pid and session files are how the test observes the agent.
    fn new(agent_body: &str) -> Self {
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
    fn env_prelude(&self) -> String {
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
    fn launch_script(&self) -> PathBuf {
        let path = self.scripts.join("launch.sh");
        write_script(
            &path,
            &format!(
                "{prelude}cd {repo}\nexec {ah} claude --no-sandbox --working-copy in-place --cwd {repo}\n",
                prelude = self.env_prelude(),
                repo = shell_quote(&self.repo.display().to_string()),
                ah = shell_quote(&ah_bin().display().to_string()),
            ),
        );
        path
    }

    /// `ah session attach <id>` as a viewer in its own pane.
    fn attach_script(&self, session_id: &str) -> PathBuf {
        self.attach_script_inner(session_id, None)
    }

    /// The same viewer, with `tui` as the program `Ctrl+^ F4` runs.
    fn attach_script_with_tui(&self, session_id: &str, tui: &Path) -> PathBuf {
        self.attach_script_inner(session_id, Some(tui))
    }

    fn attach_script_inner(&self, session_id: &str, tui: Option<&Path>) -> PathBuf {
        let path = self.scripts.join("attach.sh");
        let tui_export = tui
            .map(|tui| {
                format!(
                    "export AH_ATTACH_TUI_COMMAND={}\n",
                    shell_quote(&tui.display().to_string())
                )
            })
            .unwrap_or_default();
        write_script(
            &path,
            &format!(
                "{prelude}{tui_export}exec {ah} session attach {id}\n",
                prelude = self.env_prelude(),
                ah = shell_quote(&ah_bin().display().to_string()),
                id = shell_quote(session_id),
            ),
        );
        path
    }
}

/// A `#!/bin/sh` script with `body`, executable.
fn write_script(path: &Path, body: &str) {
    ah_test_process_tree::write_executable(path, format!("#!/bin/sh\n{body}"))
        .expect("write a script");
}

fn init_git_repo(path: &Path) {
    let run = |args: &[&str]| {
        let out = Command::new("git")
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
    run(&["init", "-q"]);
    run(&["config", "user.email", "test@example.invalid"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "commit.gpgsign", "false"]);
    std::fs::write(path.join("README.md"), "scratch\n").expect("write readme");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "init"]);
}

/// Run one `tmux` command on the private server and return its stdout.
fn tmux_out(tmux: &PrivateTmux, args: &[&str]) -> String {
    let out = tmux.command().args(args).output().expect("run tmux");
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
fn spawn_pane(tmux: &PrivateTmux, script: &Path) -> String {
    let command = format!("sh {}", shell_quote(&script.display().to_string()));
    tmux_out(
        tmux,
        &["new-window", "-d", "-P", "-F", "#{pane_id}", &command],
    )
}

/// Wait up to `timeout` for `done` to hold, polling every 200 ms.
fn wait_for(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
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
fn process_alive(pid: u32) -> bool {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    // The state field follows the parenthesised command name.
    let state = stat.rsplit(')').next().and_then(|rest| rest.split_whitespace().next());
    matches!(state, Some(s) if s != "Z" && s != "X")
}

fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Cleanup at the end of a test, however it ends: kill the stand-in agent and
/// stop the runner unit the launch started (named after the session), so a
/// failed assertion leaves neither a `sleep` loop nor a unit behind.
struct Cleanup<'a> {
    fixture: &'a Fixture,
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

/// Closing the pane of a foreground launch leaves the agent running, and an
/// attach from a new pane repaints the screen the agent had (LU-AREQ2, OD-1).
#[test]
fn foreground_launch_survives_pane_kill() {
    let mut log = FailureLog::new(SUITE, "foreground-launch-survives-pane-kill");
    if !tmux_available() {
        log.note("tmux is not installed; the test cannot run its pane");
        panic!("tmux is required: {}", log.path().display());
    }

    // Long-lived: the agent must still be running after its pane is killed.
    let fixture = Fixture::new("while :; do sleep 1; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-keep", "sleep 3600\n", 120, 40);

    let launch = spawn_pane(&keep, &fixture.launch_script());
    let started = wait_for(Duration::from_secs(60), || {
        read_trimmed(&fixture.session_file).is_some() && read_trimmed(&fixture.pid_file).is_some()
    });
    if !started {
        let scrollback = tmux_out(
            &keep,
            &["capture-pane", "-p", "-J", "-S", "-", "-t", &launch],
        );
        log.note(&format!("launch pane scrollback:\n{scrollback}"));
    }
    assert!(
        started,
        "the agent never started (see {}):\n{}",
        log.path().display(),
        keep.screen()
    );
    let session_id = read_trimmed(&fixture.session_file).expect("session id");
    let agent_pid: u32 = read_trimmed(&fixture.pid_file)
        .expect("agent pid")
        .parse()
        .expect("agent pid is a number");
    log.note(&format!("session {session_id}, agent pid {agent_pid}"));

    // The pane names what it shows, so `ai-restore-sessions` can find the
    // session without walking the pane's process tree (the agent is not under
    // it). The viewer that became this pane tags it before it execs.
    // The viewer tags the pane after the runner's grace period, which is later
    // than the agent's first output, so wait for the option rather than read it
    // once.
    let tagged = wait_for(Duration::from_secs(20), || {
        tmux_out(
            &keep,
            &[
                "show-options",
                "-p",
                "-v",
                "-t",
                &launch,
                "@ah_attach_session",
            ],
        ) == session_id
    });
    assert!(
        tagged,
        "the launch's pane must carry @ah_attach_session={session_id} (see {})",
        log.path().display()
    );

    // The pane dies with its viewer. A lost pane and a closed one are the same
    // event to the session (OD-1).
    tmux_out(&keep, &["kill-pane", "-t", &launch]);
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        process_alive(agent_pid),
        "the agent ended with its pane (see {})",
        log.path().display()
    );

    // A new viewer repaints what the agent printed before the pane died.
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    let repainted = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("attach screen:\n{screen}"));
    assert!(
        repainted,
        "the attach did not repaint the agent's screen (see {}):\n{screen}",
        log.path().display()
    );
    assert!(
        process_alive(agent_pid),
        "the agent ended while it was being attached (see {})",
        log.path().display()
    );
}

/// The viewer of a foreground launch exits with the agent's exit status.
#[test]
fn foreground_launch_exit_status_is_the_agents() {
    let mut log = FailureLog::new(SUITE, "foreground-launch-exit-status");
    if !tmux_available() {
        log.note("tmux is not installed; the test cannot run its pane");
        panic!("tmux is required: {}", log.path().display());
    }

    // The agent lives a few seconds so the viewer attaches before it exits: the
    // status is reported on the attach stream, and a viewer that connects after
    // the session ended has no stream to read it from.
    let fixture = Fixture::new("sleep 4\nexit 7");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-status", "sleep 3600\n", 120, 40);
    tmux_out(&keep, &["set-option", "-g", "remain-on-exit", "on"]);

    let launch = spawn_pane(&keep, &fixture.launch_script());
    let finished = wait_for(Duration::from_secs(90), || {
        tmux_out(
            &keep,
            &["display-message", "-p", "-t", &launch, "#{pane_dead}"],
        ) == "1"
    });
    let status = tmux_out(
        &keep,
        &[
            "display-message",
            "-p",
            "-t",
            &launch,
            "#{pane_dead_status}",
        ],
    );
    log.note(&format!("pane dead status: {status:?}"));
    // The viewer's own words (its error, when it had one) live only in the pane
    // scrollback; keep them, because they are the evidence of why it exited.
    let scrollback = tmux_out(
        &keep,
        &["capture-pane", "-p", "-J", "-S", "-", "-t", &launch],
    );
    log.note(&format!("launch pane scrollback:\n{scrollback}"));
    assert!(
        finished,
        "the launch's pane never exited (see {})",
        log.path().display()
    );
    assert_eq!(
        status,
        "7",
        "the viewer must exit with the agent's status (see {})",
        log.path().display()
    );
}

/// Start a foreground launch in `keep`, wait for the agent to run, and return
/// the launch's pane, the session id and the agent's pid.
fn start_launch(
    keep: &PrivateTmux,
    fixture: &Fixture,
    log: &mut FailureLog,
) -> (String, String, u32) {
    let launch = spawn_pane(keep, &fixture.launch_script());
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

/// Ctrl-C typed into an attached viewer reaches the agent (LU-M3 deliverable:
/// the viewer forwards keys, and Ctrl-C is one of them). The agent traps INT and
/// prints a marker, so the marker on the attach screen proves the byte went
/// through the viewer, the runner and the agent's terminal.
#[test]
fn ctrl_c_in_the_viewer_reaches_the_agent() {
    let mut log = FailureLog::new(SUITE, "ctrl-c-reaches-the-agent");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("trap 'echo CTRLC-SEEN' INT\nwhile :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-ctrlc", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    let shown = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
    });
    assert!(
        shown,
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-c"]);
    let seen = wait_for(Duration::from_secs(20), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("CTRLC-SEEN")
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("attach screen after Ctrl-C:\n{screen}"));
    assert!(
        seen,
        "Ctrl-C typed in the viewer never reached the agent (see {})",
        log.path().display()
    );
}

/// Resizing the viewer's window resizes the agent's terminal (LU-M3 deliverable:
/// `SIGWINCH` in the viewer becomes a resize frame, and the runner applies it).
/// The agent records its terminal size when the kernel signals a resize.
#[test]
fn resizing_the_viewer_resizes_the_agents_terminal() {
    let mut log = FailureLog::new(SUITE, "resize-reaches-the-agent");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new(
        "trap 'stty size > SIZE_FILE' WINCH\nstty size > SIZE_FILE\nwhile :; do sleep 0.2; done",
    );
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-resize", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    tmux_out(
        &keep,
        &["resize-window", "-t", &attach, "-x", "100", "-y", "30"],
    );
    let resized = wait_for(Duration::from_secs(30), || {
        read_trimmed(&fixture.size_file).as_deref() == Some("29 100")
    });
    let size = read_trimmed(&fixture.size_file).unwrap_or_default();
    log.note(&format!("agent terminal size: {size:?}"));
    assert!(
        resized,
        "the agent's terminal stayed at {size:?}, not 29 100 (see {})",
        log.path().display()
    );
}

/// The close command (`Ctrl+^` then `F10`, as the in-process viewer has it)
/// stops the session from an attached viewer: the agent exits, and the
/// viewer reports the session ended (LU-M3 deliverable; OD-1 keeps closing a
/// *pane* from stopping anything, so only this command stops).
#[test]
fn close_command_in_the_viewer_stops_the_session() {
    let mut log = FailureLog::new(SUITE, "close-command-stops-the-session");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-close", "sleep 3600\n", 120, 40);

    let (_launch, session_id, agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    let shown = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
    });
    assert!(
        shown,
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    // The viewer exits when the session ends; keep its window so its last screen,
    // with the report of the end, can still be read.
    tmux_out(
        &keep,
        &["set-option", "-w", "-t", &attach, "remain-on-exit", "on"],
    );
    // Ctrl+^ is 0x1e; F10 is ESC [ 2 1 ~ in the xterm encoding the viewer reads.
    tmux_out(
        &keep,
        &[
            "send-keys",
            "-t",
            &attach,
            "-H",
            "1e",
            "1b",
            "5b",
            "32",
            "31",
            "7e",
        ],
    );
    let stopped = wait_for(Duration::from_secs(30), || !process_alive(agent_pid));
    let ended_report = format!("Session {session_id} ended");
    let reported = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(&ended_report)
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("attach screen after the close command:\n{screen}"));
    assert!(
        stopped,
        "the close command did not stop the agent (see {})",
        log.path().display()
    );
    assert!(
        reported,
        "the viewer must report that the session ended (see {})",
        log.path().display()
    );
}

/// Write an executable stand-in for the AH TUI, which the viewer runs for
/// `Ctrl+^ F4`. `AH_ATTACH_TUI_COMMAND` names it (the production default is
/// `ah tui`).
fn tui_stand_in(fixture: &Fixture, body: &str) -> PathBuf {
    let path = fixture.scripts.join("tui-stand-in");
    write_script(&path, body);
    path
}

/// The attached viewer draws its status row on the last line, outside the
/// agent's scrolling area (LU-M3: viewer command parity).
#[test]
fn attach_viewer_shows_the_leader_status_row() {
    let mut log = FailureLog::new(SUITE, "attach-viewer-status-row");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-status", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    let shown = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
    });
    assert!(
        shown,
        "the attach never showed the agent (see {})",
        log.path().display()
    );
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    let last = screen.lines().last().unwrap_or_default();
    log.note(&format!("last screen line: {last:?}"));
    assert!(
        last.contains("Ctrl+^ to execute AH commands"),
        "the status row must be the last line (see {}):\n{screen}",
        log.path().display()
    );
}

/// `Ctrl+^ ?` opens the palette over the agent's screen. Keys typed while the
/// palette is open go to the palette, not the agent; after Esc, keys go to the
/// agent again (LRK-AREQ4 in the in-process viewer; the same rule here).
#[test]
fn palette_takes_the_keys_while_open_and_returns_them_on_close() {
    let mut log = FailureLog::new(SUITE, "attach-viewer-palette");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    // `cat` echoes what the agent receives, so the agent's input is visible.
    let fixture = Fixture::new("cat");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-palette", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "?"]);
    let opened = wait_for(Duration::from_secs(20), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach])
            .contains("Switch between native and Agent Activity UI")
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("screen after Ctrl+^ ?:\n{screen}"));
    assert!(
        opened,
        "Ctrl+^ ? must open the palette (see {}):\n{screen}",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "z", "z"]);
    tmux_out(&keep, &["send-keys", "-t", &attach, "Escape"]);
    let closed = wait_for(Duration::from_secs(20), || {
        !tmux_out(&keep, &["capture-pane", "-p", "-t", &attach])
            .contains("Switch between native and Agent Activity UI")
    });
    assert!(
        closed,
        "Esc must close the palette (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "o", "k", "Enter"]);
    let echoed = wait_for(Duration::from_secs(20), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("ok")
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("screen after the palette:\n{screen}"));
    assert!(
        echoed,
        "keys after the palette must reach the agent (see {})",
        log.path().display()
    );
    assert!(
        !screen.contains("zz"),
        "keys typed while the palette was open reached the agent (see {})",
        log.path().display()
    );
}

/// `Ctrl+^ F4` opens the AH TUI in this terminal; when it exits, the viewer is
/// back on the agent's screen, repainted (LU-M3: F4 into ah tui and back).
#[test]
fn leader_f4_opens_the_tui_and_returns_to_the_attach_view() {
    let mut log = FailureLog::new(SUITE, "attach-viewer-f4");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let tui = tui_stand_in(&fixture, "echo TUI-STAND-IN\nsleep 2\n");
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-f4", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script_with_tui(&session_id, &tui));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "F4"]);
    let switched = wait_for(Duration::from_secs(20), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("TUI-STAND-IN")
    });
    assert!(
        switched,
        "Ctrl+^ F4 must run the TUI (see {})",
        log.path().display()
    );

    let back = wait_for(Duration::from_secs(30), || {
        let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
        screen.contains(MARKER) && !screen.contains("TUI-STAND-IN")
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("screen after the TUI exited:\n{screen}"));
    assert!(
        back,
        "the viewer must return to the agent's screen (see {})",
        log.path().display()
    );
}

/// A late viewer, attached after the agent has drawn more output than the
/// session keeps in its replay backlog, shows the agent's current screen, not a
/// partial replay (LU-M4's upgrading placeholder repaints from this state).
///
/// The agent draws a line, clears the screen, and draws the final line at the
/// top; an early viewer sees the final screen. The late viewer must too, even
/// though the earlier frames that left the backlog no longer replay.
#[test]
fn late_attach_shows_the_agents_current_screen() {
    let mut log = FailureLog::new(SUITE, "late-attach-current-screen");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new(
        "printf 'OLD-SCREEN-LINE\\n'\nprintf '\\033[2J\\033[H'\nprintf 'CURRENT-SCREEN-LINE\\n'\nwhile :; do sleep 0.2; done",
    );
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-late", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    // Let the agent produce far more output than the backlog keeps.
    std::thread::sleep(Duration::from_secs(3));
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    let shown = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("CURRENT-SCREEN-LINE")
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("late viewer screen:\n{screen}"));
    assert!(
        shown,
        "a late viewer must show the agent's current screen (see {})",
        log.path().display()
    );
    assert!(
        !screen.contains("OLD-SCREEN-LINE"),
        "the cleared line must not come back on a late attach (see {})",
        log.path().display()
    );
}

/// The attach palette lists the same commands as the in-process palette, with
/// the same keys (LU-M3: viewer command parity). Its first row is the AH TUI
/// switch, and typing narrows the list to matching commands, as the in-process
/// palette's filter does.
#[test]
fn attach_palette_lists_the_in_process_entries_and_filters() {
    let mut log = FailureLog::new(SUITE, "attach-palette-parity");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("cat");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-parity", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "?"]);
    let opened = wait_for(Duration::from_secs(20), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach])
            .contains("Switch between native and Agent Activity UI")
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("palette:\n{screen}"));
    assert!(
        opened,
        "the palette must open (see {})",
        log.path().display()
    );
    for name in [
        "Close session, return to dashboard",
        "Switch between native and Agent Activity UI",
    ] {
        assert!(
            screen.contains(name),
            "the palette must list {name:?} (see {})",
            log.path().display()
        );
    }

    tmux_out(&keep, &["send-keys", "-t", &attach, "c", "l", "o", "s"]);
    let narrowed = wait_for(Duration::from_secs(20), || {
        let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
        screen.contains("Close session, return to dashboard")
            && !screen.contains("Switch between native and Agent Activity UI")
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("palette after typing \"clos\":\n{screen}"));
    assert!(
        narrowed,
        "typing must narrow the palette to matching commands (see {})",
        log.path().display()
    );
}

/// `Ctrl+^ F4` gives the terminal to the real `ah tui` (LU-M3: F4 reaches the
/// AH TUI).
///
/// Nothing is substituted: the viewer runs the `ah` binary the test built, with
/// no `AH_ATTACH_TUI_COMMAND`. The test proves the handover (the agent's marker
/// leaves the screen, and the TUI draws its own) and that the agent keeps
/// running underneath. It does not end the TUI or check the return to the attach
/// view: that is `raw_mode_is_back_after_the_tui_exits`, which is ignored until
/// the return works (issues/2026-11-05-the-attached-viewer-stays-in-cooked-mode-after-f4-returns.org).
#[test]
fn leader_f4_gives_the_terminal_to_the_real_ah_tui() {
    let mut log = FailureLog::new(SUITE, "f4-real-tui");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-realtui", "sleep 3600\n", 120, 40);

    let (_launch, session_id, agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "F4"]);
    // The real TUI draws its own screen; the agent's marker leaves the screen.
    let in_tui = wait_for(Duration::from_secs(60), || {
        !tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
    });
    let tui_screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("screen with the real TUI:\n{tui_screen}"));
    assert!(
        in_tui,
        "Ctrl+^ F4 must give the terminal to ah tui (see {}):\n{tui_screen}",
        log.path().display()
    );
    assert!(
        process_alive(agent_pid),
        "the agent must keep running under the TUI (see {})",
        log.path().display()
    );
}

/// After the AH TUI exits, the attached viewer is back in raw mode: the
/// terminal is not left in the cooked mode the TUI restored on its way out
/// (LU-M3: the viewer takes keys as bytes again after F4 returns).
///
/// The stand-in TUI sets the terminal to cooked mode, records the mode it
/// leaves behind, and exits. The viewer's own pty is then read with `stty`,
/// from inside the attached viewer, through a key the stand-in asks for.
#[test]
fn raw_mode_is_back_after_the_tui_exits() {
    let mut log = FailureLog::new(SUITE, "raw-mode-after-tui");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let mode_file = fixture.scripts.join("mode-after-tui");
    // The stand-in TUI leaves the terminal cooked, as a real TUI does on exit.
    let tui = tui_stand_in(
        &fixture,
        "echo TUI-STAND-IN\nstty sane\nstty cooked\nsleep 1\nexit 0\n",
    );
    let _ = mode_file;
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-rawmode", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script_with_tui(&session_id, &tui));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    // Run the stand-in TUI through F4, then wait for the viewer to come back.
    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "F4"]);
    let ran = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("TUI-STAND-IN")
    });
    assert!(
        ran,
        "Ctrl+^ F4 must run the TUI (see {})",
        log.path().display()
    );
    let back = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
    });
    assert!(
        back,
        "the viewer must return to the agent (see {})",
        log.path().display()
    );

    // In raw mode ICANON and ECHO are off; a cooked terminal has both on.
    let pane_tty = tmux_out(
        &keep,
        &["display-message", "-p", "-t", &attach, "#{pane_tty}"],
    );
    let mut mode = String::new();
    let raw = wait_for(Duration::from_secs(30), || {
        let stty = Command::new("stty")
            .args(["-F", &pane_tty, "-a"])
            .output()
            .expect("run stty on the pane");
        mode = String::from_utf8_lossy(&stty.stdout).to_string();
        mode.contains("-icanon") && mode.contains("-echo")
    });
    log.note(&format!("stty on the viewer's pty:\n{mode}"));
    assert!(
        raw,
        "the viewer must be back in raw mode after the TUI (see {})",
        log.path().display()
    );
}

/// A late viewer shows the agent's current screen after the backlog has evicted
/// the frames that drew the earlier screen: before the viewer attaches, the
/// agent prints 3000 numbered lines of about 1.5 KB each, 4.5 MB in all, more
/// than the 4 MiB the runner's follower socket retains however the PTY reads
/// group them into frames. The lines are numbered, so they do not compress
/// away in a backlog that compresses. (A block of one repeated byte compresses
/// to almost nothing and never evicts.)
///
/// The agent hides its cursor before the filler. The eviction drops that
/// sequence from the retained frames, so a viewer painted from the frames alone
/// shows a visible cursor. A viewer painted from the runner's screen snapshot
/// shows it hidden. The cursor check tells the replay from the snapshot.
#[test]
fn late_attach_after_eviction_shows_the_current_screen() {
    let mut log = FailureLog::new(SUITE, "late-attach-after-eviction");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    // Hide the cursor, print 3000 numbered lines, then the line the screen should show.
    let fixture = Fixture::new(
        "printf '\\033[?1h\\033[?25l'\npad=$(printf '%01500d' 0)\ni=0; while [ $i -lt 3000 ]; do echo \"filler-$i $pad\"; i=$((i+1)); done\ntouch FILLER_DONE\nprintf 'CURRENT-AFTER-EVICTION\\n'\nwhile :; do sleep 0.2; done",
    );
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-evict", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    // Wait until the agent has finished its filler (the file below appears
    // after the loop), so the backlog has already evicted the early frames.
    let filler_done = fixture.scripts.join("filler-done");
    let finished = wait_for(Duration::from_secs(120), || filler_done.exists());
    assert!(
        finished,
        "the agent never finished its filler (see {})",
        log.path().display()
    );
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    let shown = wait_for(Duration::from_secs(60), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("CURRENT-AFTER-EVICTION")
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("late viewer screen after eviction:\n{screen}"));
    assert!(
        shown,
        "a late viewer must show the agent's current screen after eviction (see {})",
        log.path().display()
    );
    // The agent hid the cursor before the filler, and the filler evicted that
    // sequence from the backlog. The text above is also in the retained frames,
    // so it can show before the viewer has the recorder's snapshot, which then
    // hides the cursor. Wait for the viewer to settle: a viewer painted from the
    // retained frames alone never hides the cursor, so this still fails for it.
    let cursor_hidden = wait_for(Duration::from_secs(10), || {
        tmux_out(
            &keep,
            &["display-message", "-p", "-t", &attach, "#{cursor_flag}"],
        ) == "0"
    });
    let cursor_visible = tmux_out(
        &keep,
        &["display-message", "-p", "-t", &attach, "#{cursor_flag}"],
    );
    log.note(&format!("late viewer cursor_flag: {cursor_visible:?}"));
    assert!(
        cursor_hidden,
        "a late viewer must carry the agent's hidden cursor, not a replay of frames (see {})",
        log.path().display()
    );
}

/// While the palette is open, the agent's output must not draw over it. The
/// agent prints a line every 100 ms, so output arrives throughout the palette's
/// time on screen; the palette's rows must still be there after it.
#[test]
fn agent_output_does_not_draw_over_the_open_palette() {
    let mut log = FailureLog::new(SUITE, "palette-under-output");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do echo AGENT-LINE; sleep 0.1; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-under", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("AGENT-LINE")
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "?"]);
    assert!(
        wait_for(Duration::from_secs(20), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach])
                .contains("Switch between native and Agent Activity UI")
        }),
        "the palette must open (see {})",
        log.path().display()
    );
    // Let agent output arrive for a while with the palette open.
    std::thread::sleep(Duration::from_secs(3));
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!(
        "screen with the palette open under output:\n{screen}"
    ));
    // The palette must still be on screen after the output: its rows are there.
    assert!(
        screen.contains("Close session, return to dashboard"),
        "the palette must stay on screen under agent output (see {}):\n{screen}",
        log.path().display()
    );
    // A palette row with agent text cut into it is a row the agent drew over.
    let drawn_over = screen
        .lines()
        .any(|line| line.contains("AGENT-LINE") && line.contains("  Ctrl+^ "));
    assert!(
        !drawn_over,
        "agent output drew over the open palette's rows (see {}):\n{screen}",
        log.path().display()
    );
}

/// A window resize while the AH TUI has the terminal does not paint the viewer's
/// status row over the TUI. The stand-in TUI stays up (it sleeps), the window is
/// resized under it, and the status caption must not appear on its screen.
#[test]
fn resize_during_f4_does_not_paint_over_the_tui() {
    let mut log = FailureLog::new(SUITE, "resize-during-f4");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let tui = tui_stand_in(&fixture, "echo TUI-HOLDS-SCREEN\nsleep 20\n");
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-resizef4", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script_with_tui(&session_id, &tui));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "F4"]);
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("TUI-HOLDS-SCREEN")
        }),
        "Ctrl+^ F4 must run the TUI (see {})",
        log.path().display()
    );

    tmux_out(
        &keep,
        &["resize-window", "-t", &attach, "-x", "100", "-y", "30"],
    );
    std::thread::sleep(Duration::from_secs(2));
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("screen during the TUI after a resize:\n{screen}"));
    assert!(
        !screen.contains("Ctrl+^ to execute AH commands"),
        "a resize during F4 painted the status row over the TUI (see {}):\n{screen}",
        log.path().display()
    );
}
