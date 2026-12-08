// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
// Linux and macOS: the launch (`ah claude --no-sandbox --working-copy
// in-place --fs-snapshots disable --home-isolation host` in a private tmux
// server) runs on both, and the process tree is read from `/proc` on Linux
// and from one `ps` listing on macOS (`descendants`). Windows has no tmux.
#![cfg(any(target_os = "linux", target_os = "macos"))]

//! The session TUI opens its workspace tools in the multiplexer it runs in
//! (`specs/TUI-PRD.md` § Task Window and Workspace Tools, TWT-AREQ2; M3 of
//! `milestones/2026-11-17-TUI-Workspace-Tools.milestones.org`).
//!
//! * `e2e_workspace_tool_opens_once_then_focuses`: leader `t` opens the
//!   terminal in a new tmux window named after the session and the tool,
//!   its pane marked `@ah_workspace_tool=<session>:terminal`, focused, its
//!   shell run through `ah session run` in the session's workspace; leader
//!   `t` again (focus moved back to the session's window first) focuses that
//!   pane and opens no other.
//! * `e2e_workspace_tool_open_new_opens_a_second`: the palette's "Open
//!   another terminal" opens a second marked pane while the first is open.
//! * `e2e_workspace_tool_nonzero_exit_holds_the_pane`: a tool that exits 1
//!   keeps its pane, showing the status and "press any key to close", and a
//!   key closes it; a tool that exits 0 closes its window.
//! * `e2e_workspace_tool_split_uses_the_split_routine`: `placement = split`
//!   opens each tool through the viewer's split routine: one marked pane in
//!   the side split, the session's pane keeping its half, a second tool
//!   subdividing the side split.
//! * `e2e_workspace_tool_survives_session_end`: ending the session (the
//!   agent exits, the recorder closes) leaves the terminal's marked pane
//!   open and its shell running.
//! * `e2e_workspace_tool_found_after_tui_restart`: a fresh viewer process with
//!   a new port (`src/bin/workspace_tools_viewer_probe.rs`, a stand-in for a
//!   restart: the live recorder cannot restart while its session runs) finds
//!   the editor pane the first viewer marked and focuses it.
//!
//! ## What runs
//!
//! The production `ah claude` launch (`--no-sandbox --working-copy in-place
//! --fs-snapshots disable --home-isolation host`) runs in a pane of a private
//! tmux server (`common/private_tmux.rs`: its own socket and `TMUX_TMPDIR`,
//! no configuration, killed when the test ends), so its live recorder runs
//! inside tmux exactly as in a task window, and tmux itself sets `TMUX` and
//! `TMUX_PANE` in the pane. Keys are typed with `tmux send-keys` into the
//! recorder's pane by its id. A tmux client is attached from a
//! pseudo-terminal the test owns, because tmux focuses a window only for a
//! session that has a client.
//!
//! The server is started with the launch's isolated environment (its own
//! `AH_HOME`, daemon, sockets and XDG directories, none of the caller's
//! `AH_*` variables or command-trace shim), because a window the session TUI
//! opens takes the server's environment: the `ah session run` in it must
//! reach this launch's daemon. The launch's daemon is stopped by
//! [`PrivateDaemon`]'s drop, by the pid it recorded.
//!
//! ## The stand-in (why it is needed)
//!
//! The `claude` the launch runs is a shell script named by
//! `AH_CLAUDE_BINARY` that records its session id and sleeps: what is under
//! test is the session TUI's tools and `ah session run`, not an agent, and a
//! placeholder key with no endpoint means nothing can reach a provider. The
//! tools are configured in the launch's user configuration
//! (`$AH_HOME/config.toml`) with shell lines that show or record what they
//! did. Nothing in Agent Harbor is replaced: the recorder, the daemon, the
//! tmux adapter and `ah session run` are the production ones.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_tmux.rs"]
mod private_tmux;
use private_tmux::{PrivateTmux, server_command, shell_quote, tmux_available};

#[path = "common/private_daemon.rs"]
mod private_daemon;
use private_daemon::PrivateDaemon;

#[path = "common/launch_fixture.rs"]
mod launch_fixture;
use launch_fixture::{ah_bin, ambient_names, git, processes_under, tmux_out, write_script};

const SUITE: &str = "workspace-tools-e2e";

/// How long the launch may take to show its live viewer: a debug launch
/// starts its daemon cold, which took over a minute on a loaded host.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(180);

/// How long an opened tool may take to appear, run and settle: its pane runs
/// a debug `ah session run`, which asks the daemon for the session first.
const TOOL_TIMEOUT: Duration = Duration::from_secs(60);

/// `keys:ah-leader`'s default, as a tmux key name: `C-^` sends 0x1E
/// (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ2).
const LEADER: &str = "C-^";

/// The live recorder's leader caption: the viewer is up and reading keys.
const LEADER_CAPTION: &str = "Ctrl+6 then key";

/// The pane option a tool's pane carries (TWT-AREQ2).
const MARKER: &str = "@ah_workspace_tool";

/// One pane of the private server, as `list-panes -a` reports it.
#[derive(Debug, Clone)]
struct PaneRow {
    pane: String,
    window: String,
    window_name: String,
    marker: String,
    dead: bool,
    /// The pane's window is its session's current window and the pane its
    /// window's active pane: what the attached client shows and types into.
    focused: bool,
    current_path: String,
    pid: u32,
}

/// A pane's place in its window, and the split routine's marker on it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Geometry {
    pane: String,
    /// `@ah_side_split`: the anchor pane a split-routine pane was opened
    /// beside, empty on other panes.
    side_split: String,
    left: u16,
    top: u16,
    width: u16,
    height: u16,
    window_width: u16,
    window_height: u16,
    window: String,
}

/// The launch of a live session in its private tmux server.
struct Tools {
    /// Removed last: the daemon, the tmux server and the processes under it
    /// are stopped first (see [`Drop`]).
    root: tempfile::TempDir,
    base: PathBuf,
    workspace: PathBuf,
    agent_pid_file: PathBuf,
    session_id: String,
    recorder_pane: String,
    client: Option<AttachedClient>,
    tmux: Option<PrivateTmux>,
    daemon: PrivateDaemon,
    log: FailureLog,
}

impl Tools {
    /// Launch `ah claude` with the stand-in agent and `workspace_tools` (the
    /// body of a `[workspace-tools]` section) in its user configuration, in a
    /// private tmux server; wait for the live viewer and attach a client.
    fn launch(name: &str, workspace_tools: &str) -> Self {
        Self::launch_with(name, workspace_tools, "")
    }

    /// [`Self::launch`] with `more_config` (whole TOML sections) after the
    /// `[workspace-tools]` section.
    fn launch_with(name: &str, workspace_tools: &str, more_config: &str) -> Self {
        let mut log = FailureLog::new(SUITE, name);
        // Fail rather than skip: these tests are the milestone's evidence.
        assert!(
            tmux_available(),
            "tmux is required for {name} (see {})",
            log.path().display()
        );
        // Under `/tmp` and short: the daemon's control socket and tmux's
        // socket must fit `SUN_LEN`.
        let root = tempfile::Builder::new().prefix("wt-").tempdir_in("/tmp").expect("temp root");
        let base = root.path().canonicalize().expect("canonical root");
        let (ah_home, home, workspace, scripts, xdg, tmux_dir) = (
            base.join("ah"),
            base.join("home"),
            base.join("work"),
            base.join("scripts"),
            base.join("xdg"),
            base.join("tm"),
        );
        for dir in [&ah_home, &home, &workspace, &scripts, &xdg, &tmux_dir] {
            std::fs::create_dir_all(dir).expect("create a fixture directory");
        }
        std::fs::write(
            ah_home.join("config.toml"),
            format!("[workspace-tools]\n{workspace_tools}\n\n{more_config}\n"),
        )
        .expect("write the user configuration");
        git(&workspace, &["init", "-q", "-b", "main"]);
        git(
            &workspace,
            &[
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "user.name=T",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        );

        let agent_pid_file = base.join("agent.pid");
        let session_file = base.join("agent.session");
        let agent = scripts.join("fake-claude");
        write_script(
            &agent,
            &format!(
                "if [ \"$1\" = \"--version\" ]; then echo '2.1.312 (Claude Code)'; exit 0; fi\n\
                 echo \"$$\" > {pid}\n\
                 printf '%s' \"$AH_SESSION_ID\" > {session}.tmp && mv {session}.tmp {session}\n\
                 echo WT-AGENT-READY\n\
                 while [ ! -f {release} ]; do sleep 0.2; done\n\
                 echo WT-AGENT-DONE\n\
                 exit 0\n",
                pid = shell_quote(&agent_pid_file.display().to_string()),
                session = shell_quote(&session_file.display().to_string()),
                release = shell_quote(&base.join("release-agent").display().to_string()),
            ),
        );
        let launch = scripts.join("launch.sh");
        write_script(
            &launch,
            &format!(
                "cd {work}\n\
                 {ah} claude --no-sandbox --working-copy in-place --fs-snapshots disable \
                 --home-isolation host 2>>{stderr}\n\
                 printf '\\r\\nAH-EXITED %s\\n' \"$?\"\n\
                 exec sleep 600\n",
                work = shell_quote(&workspace.display().to_string()),
                ah = shell_quote(&ah_bin().display().to_string()),
                stderr = shell_quote(&base.join("launch.stderr").display().to_string()),
            ),
        );

        let daemon = PrivateDaemon::new(&ah_home);
        let tmux = PrivateTmux::start_running_configured(
            &tmux_dir,
            "wt",
            &[format!("sh {}", shell_quote(&launch.display().to_string()))],
            200,
            50,
            |command| {
                // The server's environment is every window's: the launch's
                // isolated one, without the caller's session or shim.
                for name in ambient_names() {
                    command.env_remove(name);
                }
                for (key, _) in std::env::vars_os() {
                    let key = key.to_string_lossy();
                    if key.starts_with("CLAUDE") || key.starts_with("ANTHROPIC") {
                        command.env_remove(key.as_ref());
                    }
                }
                daemon.configure(command);
                command
                    .env("HOME", &home)
                    .env("AH_CACHE_HOME", ah_home.join("cache"))
                    .env("XDG_RUNTIME_DIR", ah_home.join("s"))
                    .env("XDG_DATA_HOME", xdg.join("data"))
                    .env("XDG_CONFIG_HOME", xdg.join("config"))
                    .env("XDG_CACHE_HOME", xdg.join("cache"))
                    .env("SHELL", "/bin/sh")
                    .env("TERM", "xterm-256color")
                    .env("AH_CLAUDE_BINARY", &agent)
                    .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
                    .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9");
            },
        );
        let recorder_pane = tmux_out(&tmux, &["display-message", "-p", "-t", "t", "#{pane_id}"]);
        log.note(&format!(
            "recorder pane {recorder_pane}, base {}",
            base.display()
        ));

        let mut tools = Self {
            root,
            base,
            workspace,
            agent_pid_file,
            session_id: String::new(),
            recorder_pane,
            client: None,
            tmux: Some(tmux),
            daemon,
            log,
        };
        tools.wait_for_pane(
            &tools.recorder_pane.clone(),
            "the live viewer is up",
            |screen| screen.contains(LEADER_CAPTION) || screen.contains("AH-EXITED"),
        );
        let screen = tools.capture(&tools.recorder_pane.clone());
        assert!(
            !screen.contains("AH-EXITED"),
            "the launch ended at start (see {}):\n{screen}\n{}",
            tools.log.path().display(),
            std::fs::read_to_string(tools.base.join("launch.stderr")).unwrap_or_default()
        );
        // The viewer is drawn before the agent starts: wait for the stand-in
        // to record the session id it was handed.
        let deadline = Instant::now() + LAUNCH_TIMEOUT;
        tools.session_id = loop {
            let id = std::fs::read_to_string(&session_file)
                .ok()
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty());
            if let Some(id) = id {
                break id;
            }
            if Instant::now() > deadline {
                let screen = tools.capture(&tools.recorder_pane.clone());
                panic!(
                    "the stand-in agent was handed its session id (see {}); screen:\n{screen}\n{}",
                    tools.log.path().display(),
                    std::fs::read_to_string(tools.base.join("launch.stderr")).unwrap_or_default()
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        tools.log.note(&format!("session {}", tools.session_id));
        let socket = tools.tmux().socket().to_string();
        tools.client = Some(AttachedClient::attach(&tmux_dir, &socket, &mut tools.log));
        // Let the recorder settle after the client's resize.
        std::thread::sleep(Duration::from_millis(800));
        tools
    }

    fn tmux(&self) -> &PrivateTmux {
        self.tmux.as_ref().expect("the tmux server runs")
    }

    fn tmux_out(&self, args: &[&str]) -> String {
        tmux_out(self.tmux(), args)
    }

    fn capture(&self, pane: &str) -> String {
        self.tmux_out(&["capture-pane", "-p", "-J", "-t", pane])
    }

    /// Wait until `done` holds for `pane`'s screen; panics with it otherwise.
    fn wait_for_pane(&mut self, pane: &str, what: &str, done: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + LAUNCH_TIMEOUT;
        loop {
            let screen = self.capture(pane);
            if done(&screen) {
                self.log.note(&format!("== {what}: ok\n{screen}"));
                return screen;
            }
            if Instant::now() > deadline {
                self.log.note(&format!("== {what}: TIMEOUT\n{screen}"));
                panic!(
                    "timed out waiting for {what}; screen:\n{screen}\nlog: {}",
                    self.log.path().display()
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Type `keys` (tmux key names) into the recorder's pane.
    fn press(&mut self, keys: &[&str]) {
        let recorder = self.recorder_pane.clone();
        self.press_in(&recorder, keys);
    }

    /// Type `keys` (tmux key names) into `pane`.
    fn press_in(&mut self, pane: &str, keys: &[&str]) {
        self.log.note(&format!("press {keys:?} in {pane}"));
        let status = self
            .tmux()
            .command()
            .args(["send-keys", "-t", pane])
            .args(keys)
            .status()
            .expect("tmux send-keys");
        assert!(status.success(), "tmux send-keys {keys:?}");
    }

    /// Press `keys` until a pane marked as `tool` of this session exists. A
    /// viewer that has just drawn its first screen may not read keys yet, so
    /// a press that opened nothing within a few seconds is repeated (at most
    /// three times). Repeating cannot open a second tool: the tool's key
    /// focuses a marked pane instead.
    fn press_until_tool(&mut self, keys: &[&str], tool: &str) {
        for attempt in 1..=3 {
            self.press(keys);
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if !self.tool_panes(tool).is_empty() {
                    self.log.note(&format!("{keys:?} opened {tool} after {attempt} press(es)"));
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            self.log.note(&format!("{keys:?}: press {attempt} opened nothing yet"));
        }
    }

    /// Every pane of the server.
    fn panes(&self) -> Vec<PaneRow> {
        let format = format!(
            "#{{pane_id}}\t#{{window_id}}\t#{{window_name}}\t#{{{MARKER}}}\t#{{pane_dead}}\t\
             #{{window_active}}#{{pane_active}}\t#{{pane_current_path}}\t#{{pane_pid}}"
        );
        self.tmux_out(&["list-panes", "-a", "-F", &format])
            .lines()
            .filter_map(|line| {
                let fields: Vec<&str> = line.split('\t').collect();
                (fields.len() == 8).then(|| PaneRow {
                    pane: fields[0].to_string(),
                    window: fields[1].to_string(),
                    window_name: fields[2].to_string(),
                    marker: fields[3].to_string(),
                    dead: fields[4] == "1",
                    focused: fields[5] == "11",
                    current_path: fields[6].to_string(),
                    pid: fields[7].parse().unwrap_or(0),
                })
            })
            .collect()
    }

    /// Every pane's geometry and split-routine marker.
    fn geometry(&self) -> Vec<Geometry> {
        let format = "#{pane_id}\t#{@ah_side_split}\t#{pane_left}\t#{pane_top}\t#{pane_width}\t\
                      #{pane_height}\t#{window_width}\t#{window_height}\t#{window_id}";
        self.tmux_out(&["list-panes", "-a", "-F", format])
            .lines()
            .filter_map(|line| {
                let f: Vec<&str> = line.split('\t').collect();
                let n = |i: usize| f.get(i).and_then(|v| v.parse::<u16>().ok());
                (f.len() == 9).then(|| Geometry {
                    pane: f[0].to_string(),
                    side_split: f[1].to_string(),
                    left: n(2).unwrap_or(0),
                    top: n(3).unwrap_or(0),
                    width: n(4).unwrap_or(0),
                    height: n(5).unwrap_or(0),
                    window_width: n(6).unwrap_or(0),
                    window_height: n(7).unwrap_or(0),
                    window: f[8].to_string(),
                })
            })
            .collect()
    }

    /// The pane tmux shows the attached client: the active pane of the
    /// session's current window.
    fn active_pane(&self) -> String {
        self.tmux_out(&["display-message", "-p", "-t", "t:", "#{pane_id}"])
    }

    /// The live panes marked as `tool` of this session.
    fn tool_panes(&self, tool: &str) -> Vec<PaneRow> {
        let marker = format!("{}:{tool}", self.session_id);
        self.panes()
            .into_iter()
            .filter(|row| row.marker == marker && !row.dead)
            .collect()
    }

    /// Poll the server's panes until `done` holds; panics with them and
    /// `what` otherwise.
    fn wait_for_panes(&mut self, what: &str, done: impl Fn(&[PaneRow]) -> bool) -> Vec<PaneRow> {
        let deadline = Instant::now() + TOOL_TIMEOUT;
        loop {
            let panes = self.panes();
            if done(&panes) {
                self.log.note(&format!("== {what}: ok\n{panes:#?}"));
                return panes;
            }
            if Instant::now() > deadline {
                self.log.note(&format!("== {what}: TIMEOUT\n{panes:#?}"));
                self.note_tool_screens(&panes);
                panic!(
                    "timed out waiting for {what}; panes:\n{panes:#?}\nlog: {}",
                    self.log.path().display()
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Log every pane's screen but the recorder's, for a failure's evidence.
    fn note_tool_screens(&mut self, panes: &[PaneRow]) {
        for row in panes.iter().filter(|row| row.pane != self.recorder_pane) {
            let screen = self.capture(&row.pane);
            self.log.note(&format!("== pane {} screen:\n{screen}", row.pane));
        }
        let recorder = self.capture(&self.recorder_pane.clone());
        self.log.note(&format!("== recorder screen:\n{recorder}"));
    }

    /// Make the recorder's window the one the client shows.
    fn focus_the_recorder(&mut self) {
        let window = self.tmux_out(&[
            "display-message",
            "-p",
            "-t",
            &self.recorder_pane,
            "#{window_id}",
        ]);
        self.tmux_out(&["select-window", "-t", &window]);
        let recorder = self.recorder_pane.clone();
        self.wait_for_panes("the recorder's window is shown", |panes| {
            panes.iter().any(|row| row.pane == recorder && row.focused)
        });
    }

    /// End the session the normal way: the stand-in agent exits, and Esc
    /// after the agent's exit closes the recorder, so the `ah claude` launch
    /// ends; its pane printing `AH-EXITED` is observed, not assumed.
    fn end_the_session(&mut self) {
        std::fs::write(self.base.join("release-agent"), b"").expect("release the stand-in agent");
        let recorder = self.recorder_pane.clone();
        let deadline = Instant::now() + TOOL_TIMEOUT;
        loop {
            if self.capture(&recorder).contains("AH-EXITED") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the session's launch did not end; screen:\n{}\nlog: {}",
                self.capture(&recorder),
                self.log.path().display()
            );
            let _ = self.tmux().command().args(["send-keys", "-t", &recorder, "Escape"]).status();
            std::thread::sleep(Duration::from_secs(2));
        }
        self.log.note("the session's launch ended");
    }

    /// `pane`'s screen row by row, as the terminal shows it (no joining of
    /// wrapped lines, no trimming), so a row's index is its line on screen.
    fn screen_rows(&self, pane: &str) -> Vec<String> {
        use ah_process_output::ReliableOutput as _;
        let out = self
            .tmux()
            .command()
            .args(["capture-pane", "-p", "-t", pane])
            .reliable_output()
            .expect("tmux capture-pane");
        String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect()
    }

    /// Click the left mouse button on `text`'s first cell in `pane` the way
    /// a terminal does: the attached client's terminal sends tmux an SGR
    /// mouse press and release (`CSI < 0 ; x ; y M`, then `m`; xterm's "SGR
    /// (1006)" extended coordinates,
    /// <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Extended-coordinates>),
    /// and tmux, with its `mouse` option on, hands the click to the program
    /// in the pane under it, in the mouse protocol that program asked for.
    /// A program that asked for none gets nothing, as from a real terminal.
    /// Panics when `text` is not on the pane's screen.
    fn click_on(&mut self, pane: &str, text: &str) {
        let rows = self.screen_rows(pane);
        let (row, column) = rows
            .iter()
            .enumerate()
            .find_map(|(row, line)| {
                line.find(text)
                    .map(|at| (row, unicode_width::UnicodeWidthStr::width(&line[..at])))
            })
            .unwrap_or_else(|| {
                panic!(
                    "{text:?} is not on pane {pane}'s screen:\n{}\nlog: {}",
                    rows.join("\n"),
                    self.log.path().display()
                )
            });
        // The pane's place on the client's screen (the window fills it but
        // for tmux's status line, below it).
        let offset = self.tmux_out(&[
            "display-message",
            "-p",
            "-t",
            pane,
            "#{pane_left} #{pane_top}",
        ]);
        let (left, top) = offset
            .split_once(' ')
            .and_then(|(left, top)| Some((left.parse::<usize>().ok()?, top.parse::<usize>().ok()?)))
            .unwrap_or_else(|| panic!("pane {pane}'s offset: {offset:?}"));
        self.tmux_out(&["set-option", "-g", "mouse", "on"]);
        // SGR coordinates are 1-based.
        let (x, y) = (left + column + 1, top + row + 1);
        self.log.note(&format!(
            "click {text:?} at column {x}, row {y} of the client ({pane})"
        ));
        let client = self.client.as_mut().expect("a tmux client is attached");
        client.send(format!("\x1b[<0;{x};{y}M").as_bytes());
        client.send(format!("\x1b[<0;{x};{y}m").as_bytes());
    }

    /// Whether a process of the tree under `pid` runs `ah session run` for
    /// this session: the tool runs through it, not in the pane's own shell.
    fn runs_through_session_run(&self, pid: u32) -> bool {
        let needle = format!("session run {} --tty --", self.session_id);
        descendants(pid).into_iter().any(|(_, command)| command.contains(&needle))
    }
}

impl Drop for Tools {
    fn drop(&mut self) {
        // Detach the client and stop the server (it ends every pane's
        // process group) before the daemon; the stand-in agent by the pid it
        // recorded; anything left under the root by pid.
        self.client.take();
        self.tmux.take();
        if let Ok(pid) = std::fs::read_to_string(&self.agent_pid_file) {
            let _ = Command::new("kill").args(["-KILL", pid.trim()]).status();
        }
        self.daemon.stop();
        for (pid, _) in processes_under(&self.base) {
            if pid != std::process::id() {
                let _ = Command::new("kill").args(["-KILL", &pid.to_string()]).status();
            }
        }
        // Whatever else runs in the namespace (a daemon auto-started late,
        // with no pid file yet, or one a tool's `ah session run` started),
        // found by its `AH_HOME`: every test reaps what it started.
        let reaped = self.daemon.reap_namespace(Duration::from_secs(2), Duration::from_secs(30));
        if !reaped.is_empty() {
            self.log.note(&format!("reaped namespace processes {reaped:?}"));
        }
        if std::thread::panicking() {
            let size = std::fs::metadata(self.log.path()).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes); fixture {}",
                self.log.path().display(),
                self.root.path().display()
            );
        }
    }
}

/// Every descendant of `pid`, with its command line (its arguments joined by
/// spaces). Linux: children read from `/proc/<pid>/task/*/children`, command
/// lines from `/proc/<pid>/cmdline` (`proc(5)`).
#[cfg(target_os = "linux")]
fn descendants(pid: u32) -> Vec<(u32, String)> {
    let mut found = Vec::new();
    let mut queue = vec![pid];
    while let Some(parent) = queue.pop() {
        for task in std::fs::read_dir(format!("/proc/{parent}/task"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let children =
                std::fs::read_to_string(task.path().join("children")).unwrap_or_default();
            for child in children.split_whitespace().filter_map(|c| c.parse::<u32>().ok()) {
                let command = std::fs::read(format!("/proc/{child}/cmdline"))
                    .map(|bytes| String::from_utf8_lossy(&bytes).replace('\0', " "))
                    .unwrap_or_default();
                found.push((child, command));
                queue.push(child);
            }
        }
    }
    found
}

/// Every descendant of `pid`, with its command line. macOS has no `/proc`:
/// the parent links and command lines come from one listing of every
/// process, `ps -A -ww -o pid=,ppid=,command=` (`ps(1)`: `-ww` keeps the
/// command line whole; `command` is the arguments joined by spaces, as the
/// Linux variant builds it), so the tree is read from one snapshot.
#[cfg(target_os = "macos")]
fn descendants(pid: u32) -> Vec<(u32, String)> {
    use ah_process_output::ReliableOutput as _;
    let Ok(output) = Command::new(ah_test_process_tree::ps_program())
        .args(["-A", "-ww", "-o", "pid=,ppid=,command="])
        .reliable_output()
    else {
        return Vec::new();
    };
    let listing = String::from_utf8_lossy(&output.stdout);
    let table: Vec<(u32, u32, &str)> = listing
        .lines()
        .filter_map(|line| {
            let (child, rest) = line.trim_start().split_once(char::is_whitespace)?;
            let (parent, command) = rest.trim_start().split_once(char::is_whitespace)?;
            Some((
                child.parse().ok()?,
                parent.parse().ok()?,
                command.trim_start(),
            ))
        })
        .collect();
    let mut found = Vec::new();
    let mut queue = vec![pid];
    while let Some(parent) = queue.pop() {
        for (child, _, command) in table.iter().filter(|(_, ppid, _)| *ppid == parent) {
            found.push((*child, (*command).to_string()));
            queue.push(*child);
        }
    }
    found
}

/// A tmux client attached to the private server from a pseudo-terminal this
/// test owns: tmux focuses windows (`select-window`) only in a session that
/// has a client, and the adapter skips focusing a detached session.
struct AttachedClient {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    /// The client's terminal input: what a terminal emulator sends tmux.
    writer: Box<dyn std::io::Write + Send>,
}

impl AttachedClient {
    fn attach(tmux_dir: &Path, socket: &str, log: &mut FailureLog) -> Self {
        use ah_process_output::ReliableOutput as _;
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 51,
                cols: 200,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");
        let mut command = CommandBuilder::new("tmux");
        command.args(["-L", socket, "-f", "/dev/null", "attach", "-t", "t"]);
        command.env("TMUX_TMPDIR", tmux_dir);
        command.env("TERM", "xterm-256color");
        command.env_remove("TMUX");
        command.env_remove("TMUX_PANE");
        let child = pair.slave.spawn_command(command).expect("spawn tmux attach");
        drop(pair.slave);
        // Drain the client's output so tmux never blocks writing to it.
        let mut reader = pair.master.try_clone_reader().expect("pty reader");
        std::thread::spawn(move || {
            let mut sink = [0_u8; 8192];
            while matches!(std::io::Read::read(&mut reader, &mut sink), Ok(n) if n > 0) {}
        });
        let writer = pair.master.take_writer().expect("pty writer");
        // Keep the master alive as long as the client is.
        std::mem::forget(pair.master);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let out = server_command(tmux_dir, socket).arg("list-clients").reliable_output();
            if out.is_ok_and(|o| !o.stdout.is_empty()) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the tmux client never attached; log: {}",
                log.path().display()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        log.note("client attached");
        Self { child, writer }
    }

    /// Type `bytes` into the client's terminal, as its terminal emulator
    /// would send them to tmux.
    fn send(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).expect("write to the tmux client");
        self.writer.flush().expect("flush the tmux client's input");
    }
}

impl Drop for AttachedClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// The terminal's command: a shell kept open, whose working directory is
/// what the test checks (`pane_current_path` reads the foreground process's,
/// and an interactive shell puts itself in the foreground).
const TERMINAL: &str = r#"terminal = "exec sh""#;

/// Leader `t` twice leaves one marked terminal pane, focused, whose working
/// directory is the session's workspace (TWT-AREQ2 "pressing the key twice
/// leaves one tool pane, focused; the tool's working directory is the
/// session's workspace").
///
/// Vacuity guard: before the second press the recorder's window is made the
/// one shown, so a focused tool pane afterwards is the second press's doing;
/// the pane's process tree runs `ah session run <session> --tty --`.
///
/// Negative control (verified once by hand, see the milestone): with the
/// marker lookup removed from `open_or_focus_workspace_tool` the second press
/// opens a second pane and the count assertion fails.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @spec specs/TUI-PRD.md#twt-areq2
#[test]
fn e2e_workspace_tool_opens_once_then_focuses() {
    let mut tools = Tools::launch("e2e_workspace_tool_opens_once_then_focuses", TERMINAL);
    let workspace = tools.workspace.display().to_string();
    let before = tools.panes().len();

    tools.press_until_tool(&[LEADER, "t"], "terminal");
    let panes = tools.wait_for_panes("leader t opens the terminal in the workspace", |panes| {
        panes
            .iter()
            .any(|row| row.marker.ends_with(":terminal") && row.current_path == workspace)
    });
    let opened = tools.tool_panes("terminal");
    assert_eq!(opened.len(), 1, "one terminal pane: {panes:#?}");
    let terminal = opened[0].clone();
    assert!(
        terminal.focused,
        "the opened terminal is focused: {panes:#?}"
    );
    assert_eq!(
        terminal.window_name,
        format!("ah-terminal-{}", tools.session_id),
        "the window is named after the session and the tool"
    );
    assert_eq!(panes.len(), before + 1, "one pane was added: {panes:#?}");
    assert!(
        tools.runs_through_session_run(terminal.pid),
        "the terminal runs through `ah session run` (see {})",
        tools.log.path().display()
    );

    tools.focus_the_recorder();
    tools.press(&[LEADER, "t"]);
    let terminal_pane = terminal.pane.clone();
    tools.wait_for_panes("leader t again focuses the terminal", |panes| {
        panes.iter().any(|row| row.pane == terminal_pane && row.focused)
    });
    // Whatever a second opening would do has had time to show.
    std::thread::sleep(Duration::from_secs(3));
    let panes = tools.panes();
    let terminals = tools.tool_panes("terminal");
    assert_eq!(
        terminals.iter().map(|row| row.pane.as_str()).collect::<Vec<_>>(),
        vec![terminal.pane.as_str()],
        "the second press opened no other terminal: {panes:#?}\nlog: {}",
        tools.log.path().display()
    );
    assert_eq!(panes.len(), before + 1, "no pane was added: {panes:#?}");
}

/// The command palette's "Open another terminal" opens a second marked
/// terminal pane while the first is open (TWT-AREQ2).
///
/// Vacuity guard: the first terminal is open (and the key would only focus
/// it) before the palette command runs.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @spec specs/TUI-PRD.md#twt-areq2
#[test]
fn e2e_workspace_tool_open_new_opens_a_second() {
    let mut tools = Tools::launch("e2e_workspace_tool_open_new_opens_a_second", TERMINAL);
    tools.press_until_tool(&[LEADER, "t"], "terminal");
    tools.wait_for_panes("leader t opens the terminal", |panes| {
        panes.iter().any(|row| row.marker.ends_with(":terminal") && !row.dead)
    });
    assert_eq!(tools.tool_panes("terminal").len(), 1);

    tools.focus_the_recorder();
    tools.press(&[LEADER, "?"]);
    let recorder = tools.recorder_pane.clone();
    // The palette lists the switch with its keys (`Ctrl+6 Tab`) at its top.
    tools.wait_for_pane(&recorder, "leader ? opens the palette", |screen| {
        screen.contains("Ctrl+6 Tab")
    });
    tools
        .tmux()
        .command()
        .args(["send-keys", "-t", &recorder, "-l", "another terminal"])
        .status()
        .expect("type into the palette");
    tools.wait_for_pane(
        &recorder,
        "the palette narrows to Open another terminal",
        |screen| {
            screen.contains("Open another terminal") && !screen.contains("Open another editor")
        },
    );
    tools.press(&["Enter"]);
    let session = tools.session_id.clone();
    let panes = tools.wait_for_panes("Open another terminal opens a second", |panes| {
        panes
            .iter()
            .filter(|row| row.marker == format!("{session}:terminal") && !row.dead)
            .count()
            == 2
    });
    let terminals = tools.tool_panes("terminal");
    assert_eq!(terminals.len(), 2, "{panes:#?}");
    assert_ne!(
        terminals[0].window, terminals[1].window,
        "each in a window of its own"
    );
    for terminal in &terminals {
        assert!(
            tools.runs_through_session_run(terminal.pid),
            "each terminal runs through `ah session run`"
        );
    }
}

/// A tool that exits with status 1 keeps its pane open, showing the status
/// and "press any key to close", and closes on a key; a tool that exits 0
/// closes its window (TWT-AREQ2 "When the tool exits").
///
/// Vacuity guard: the held pane stays alive (its process waits) for seconds
/// after the message; the tool that exits 0 ran (it left its file in the
/// workspace, its working directory) before its window was gone.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @spec specs/TUI-PRD.md#twt-areq2
#[test]
fn e2e_workspace_tool_nonzero_exit_holds_the_pane() {
    let mut tools = Tools::launch(
        "e2e_workspace_tool_nonzero_exit_holds_the_pane",
        "changes = \"echo CHANGES-RAN; exit 1\"\neditor = \"touch editor-ran; exit 0\"",
    );
    let before = tools.panes().len();

    tools.press_until_tool(&[LEADER, "g"], "changes");
    let session = tools.session_id.clone();
    tools.wait_for_panes("leader g opens the changes viewer", |panes| {
        panes.iter().any(|row| row.marker == format!("{session}:changes") && !row.dead)
    });
    let changes = tools.tool_panes("changes")[0].clone();
    let held = tools.wait_for_pane(
        &changes.pane,
        "the failed tool's pane shows its status",
        |screen| screen.contains("[Changes viewer exited with status 1] press any key to close"),
    );
    assert!(
        held.contains("CHANGES-RAN"),
        "the tool's own output stays: {held}"
    );
    std::thread::sleep(Duration::from_secs(3));
    let still = tools.tool_panes("changes");
    assert_eq!(
        still.iter().map(|row| row.pane.as_str()).collect::<Vec<_>>(),
        vec![changes.pane.as_str()],
        "the failed tool's pane is still open and alive: {:#?}",
        tools.panes()
    );

    tools
        .tmux()
        .command()
        .args(["send-keys", "-t", &changes.pane, "x"])
        .status()
        .expect("press a key in the held pane");
    let pane = changes.pane.clone();
    tools.wait_for_panes("a key closes the held pane", |panes| {
        panes.iter().all(|row| row.pane != pane)
    });

    tools.focus_the_recorder();
    tools.press(&[LEADER, "e"]);
    let ran = tools.workspace.join("editor-ran");
    let deadline = Instant::now() + TOOL_TIMEOUT;
    while !ran.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(
        ran.exists(),
        "the editor ran in the workspace (see {})",
        tools.log.path().display()
    );
    let title = format!("ah-editor-{session}");
    let panes = tools.wait_for_panes("the editor's window closes on status 0", |panes| {
        panes.iter().all(|row| row.window_name != title && !row.dead)
    });
    assert_eq!(panes.len(), before, "every tool pane is closed: {panes:#?}");
}

/// `placement = split` goes through the viewer's split routine
/// (`specs/Clickable-Identifiers.md` § Split routine, CLK-AREQ8; plan fixed on
/// 2026-12-01): (a) the first tool adds exactly one pane, marked both
/// `@ah_side_split=<anchor>` and `@ah_workspace_tool=<session>:<tool>`;
/// (b) the anchor, the session's pane, keeps its half of the window, side by
/// side as `session-viewer.side-split-direction = "vertical"` sets; (c) a
/// second tool subdivides the side split and does not split the anchor again.
///
/// Vacuity guard: the anchor fills the window before the first tool, and the
/// first tool's pane is narrower after the second tool (it was the one split).
///
/// Falsifying mutation (verified once by hand, see the milestone): making the
/// routine split the anchor for every request fails (c).
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @spec specs/Clickable-Identifiers.md#split-routine
#[test]
fn e2e_workspace_tool_split_uses_the_split_routine() {
    let mut tools = Tools::launch_with(
        "e2e_workspace_tool_split_uses_the_split_routine",
        "placement = \"split\"\nterminal = \"exec sh\"\neditor = \"exec sh\"",
        "[session-viewer]\nside-split-direction = \"vertical\"",
    );
    let anchor = tools.recorder_pane.clone();
    let find = |geometry: &[Geometry], pane: &str| {
        geometry.iter().find(|g| g.pane == pane).cloned().expect("pane listed")
    };
    let before = tools.geometry();
    let whole = find(&before, &anchor);
    assert_eq!(
        (whole.width, whole.height),
        (whole.window_width, whole.window_height),
        "vacuity: the session's pane fills its window before any tool: {before:#?}"
    );

    // (a) one pane, marked by the routine and as the tool.
    tools.press_until_tool(&[LEADER, "t"], "terminal");
    let session = tools.session_id.clone();
    tools.wait_for_panes("the terminal opens beside the session", |panes| {
        panes.len() == before.len() + 1
    });
    let first = tools.geometry();
    assert_eq!(
        first.len(),
        before.len() + 1,
        "exactly one pane was added: {first:#?}"
    );
    let terminal = tools.tool_panes("terminal");
    assert_eq!(terminal.len(), 1, "{first:#?}");
    let terminal_geometry = find(&first, &terminal[0].pane);
    assert_eq!(
        terminal_geometry.side_split, anchor,
        "the new pane carries ah_side_split=<anchor>: {first:#?}"
    );
    assert_eq!(terminal[0].marker, format!("{session}:terminal"));
    assert_eq!(
        terminal_geometry.window, whole.window,
        "beside the session, in its window"
    );

    // (b) the anchor keeps its half, side by side.
    let half = find(&first, &anchor);
    assert_eq!((half.left, half.top), (0, 0), "{first:#?}");
    assert_eq!(
        half.height, whole.height,
        "a vertical side split keeps the full height"
    );
    assert!(
        (i32::from(half.width) * 2 + 1 - i32::from(whole.width)).abs() <= 1,
        "the session keeps half the width: {half:?} of {whole:?}"
    );
    assert!(
        terminal_geometry.left > half.width,
        "the tool is in the other half"
    );
    assert_eq!(terminal_geometry.height, whole.height, "{first:#?}");

    // (c) a second tool subdivides the side split; the anchor is untouched.
    tools.press_until_tool(&[LEADER, "e"], "editor");
    tools.wait_for_panes("the editor opens in the side split", |panes| {
        panes.len() == before.len() + 2
    });
    let second = tools.geometry();
    assert_eq!(second.len(), before.len() + 2, "{second:#?}");
    assert_eq!(
        find(&second, &anchor),
        half,
        "the anchor is not split a second time: {second:#?}\nlog: {}",
        tools.log.path().display()
    );
    let editor = tools.tool_panes("editor");
    assert_eq!(editor.len(), 1, "{second:#?}");
    let editor_geometry = find(&second, &editor[0].pane);
    assert_eq!(editor_geometry.side_split, anchor, "{second:#?}");
    assert!(
        editor_geometry.left > half.width,
        "the editor is in the side half: {second:#?}"
    );
    let terminal_after = find(&second, &terminal[0].pane);
    assert!(
        terminal_after.width < terminal_geometry.width,
        "the terminal's pane was the one split: {terminal_geometry:?} -> {terminal_after:?}"
    );
}

/// The stand-in for "pressing the key again focuses it, also after the
/// session TUI restarts" (TWT-AREQ2), as the operator decided on 2026-12-01:
/// the live recorder hosts its agent's terminal and cannot restart while its
/// session runs, so a fresh viewer process with a new workspace-tools port
/// (`workspace_tools_viewer_probe`, the live recorder's `SwitchableSession`
/// and the production port, sharing no memory with the recorder) is started
/// on the same session and the same private tmux server. Its leader `e`
/// focuses the editor pane the recorder opened and marked: no second pane
/// opens, and tmux's active pane is the one marked before. A real restart
/// test is the issue
/// `issues/2026-12-01-workspace-tools-need-a-real-session-tui-restart-test.org`.
///
/// Vacuity guard: before the press the client shows the probe's window, so
/// the editor being focused afterwards is the probe's doing; the probe
/// reports that it handled the keys.
///
/// Falsifying mutation (verified once by hand, see the milestone): disabling
/// the marker lookup makes the probe open a second editor and the test fails.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @spec specs/TUI-PRD.md#twt-areq2
#[test]
fn e2e_workspace_tool_found_after_tui_restart() {
    let mut tools = Tools::launch(
        "e2e_workspace_tool_found_after_tui_restart",
        "editor = \"exec sh\"",
    );
    tools.press_until_tool(&[LEADER, "e"], "editor");
    let editor = tools.tool_panes("editor");
    assert_eq!(editor.len(), 1, "{:#?}", tools.panes());
    let editor_pane = editor[0].pane.clone();

    // A fresh viewer process with a new port, on the same session and server.
    let probe = format!(
        "{} {}",
        shell_quote(env!("CARGO_BIN_EXE_workspace_tools_viewer_probe")),
        shell_quote(&tools.session_id)
    );
    let workspace = tools.workspace.display().to_string();
    let probe_pane = tools.tmux_out(&[
        "new-window",
        "-P",
        "-F",
        "#{pane_id}",
        "-n",
        "probe",
        "-c",
        &workspace,
        &probe,
    ]);
    tools.log.note(&format!("probe pane {probe_pane}"));
    tools.wait_for_pane(&probe_pane, "the fresh viewer reads keys", |screen| {
        screen.contains("PROBE-READY")
    });
    let probe_pane_for_focus = probe_pane.clone();
    tools.wait_for_panes("the fresh viewer's window is shown", |panes| {
        panes.iter().any(|row| row.pane == probe_pane_for_focus && row.focused)
    });
    let before = tools.panes().len();

    let status = tools
        .tmux()
        .command()
        .args(["send-keys", "-t", &probe_pane, LEADER, "e"])
        .status()
        .expect("tmux send-keys");
    assert!(status.success());
    let editor_for_focus = editor_pane.clone();
    tools.wait_for_panes(
        "the fresh viewer's leader e focuses the earlier editor",
        |panes| panes.iter().any(|row| row.pane == editor_for_focus && row.focused),
    );
    // Whatever a second opening would do has had time to show.
    std::thread::sleep(Duration::from_secs(3));
    let screen = tools.capture(&probe_pane);
    assert!(
        screen.contains("PROBE-KEY"),
        "the probe handled the keys: {screen}"
    );
    let panes = tools.panes();
    assert_eq!(
        tools
            .tool_panes("editor")
            .iter()
            .map(|row| row.pane.clone())
            .collect::<Vec<_>>(),
        vec![editor_pane.clone()],
        "no second editor opened: {panes:#?}\nlog: {}",
        tools.log.path().display()
    );
    assert_eq!(panes.len(), before, "no pane was added: {panes:#?}");
    assert_eq!(
        tools.active_pane(),
        editor_pane,
        "focus moved to the pane marked before"
    );
}

/// Ending the session does not close the tools the user opened for it
/// (TWT-AREQ2 "When the tool exits": "Tools outlive the session: ending or
/// cancelling a session does not close tools the user opened for it").
///
/// The terminal is opened through the live recorder; then the session ends
/// the normal way: the stand-in agent exits, and Esc after the agent's exit
/// closes the recorder, so the `ah claude` launch ends (its pane prints
/// `AH-EXITED`). The terminal's pane is still there, still marked
/// `@ah_workspace_tool=<session>:terminal`, alive, and its shell is still
/// running under `ah session run`.
///
/// Vacuity guard: before the session ends the terminal runs through
/// `ah session run`; the launch's own exit is observed, not assumed.
///
/// Negative control (verified once by hand, see the milestone): a recorder
/// that kills its session's marked tool panes when it ends fails this test.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @spec specs/TUI-PRD.md#twt-areq2
#[test]
fn e2e_workspace_tool_survives_session_end() {
    let mut tools = Tools::launch("e2e_workspace_tool_survives_session_end", TERMINAL);
    tools.press_until_tool(&[LEADER, "t"], "terminal");
    let terminal = tools.tool_panes("terminal");
    assert_eq!(terminal.len(), 1, "{:#?}", tools.panes());
    let terminal = terminal[0].clone();
    let session = tools.session_id.clone();
    let workspace = tools.workspace.display().to_string();
    tools.wait_for_panes("the terminal's shell runs in the workspace", |panes| {
        panes
            .iter()
            .any(|row| row.pane == terminal.pane && row.current_path == workspace)
    });
    assert!(
        tools.runs_through_session_run(terminal.pid),
        "vacuity: the terminal runs through `ah session run` (see {})",
        tools.log.path().display()
    );

    // End the session: the agent exits, then Esc closes the recorder.
    tools.end_the_session();

    // Whatever an ended session would do to its tools has had time to show.
    std::thread::sleep(Duration::from_secs(5));
    let panes = tools.panes();
    let after = panes.iter().find(|row| row.pane == terminal.pane).unwrap_or_else(|| {
        panic!(
            "the terminal's pane is gone after the session ended: {panes:#?}\nlog: {}",
            tools.log.path().display()
        )
    });
    assert!(!after.dead, "the terminal's pane is alive: {after:?}");
    assert_eq!(
        after.marker,
        format!("{session}:terminal"),
        "and still marked"
    );
    assert!(
        tools.runs_through_session_run(after.pid),
        "its shell still runs under `ah session run` (see {})",
        tools.log.path().display()
    );
}

/// The post-record viewer opens the recorded session's tools from its status
/// row's keyless chips (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ13; the
/// post-record viewer has no leader), in the session's workspace although
/// the session has ended (`specs/TUI-PRD.md` § Task Window and Workspace
/// Tools, TWT-AREQ2: "their working directory remains the session's
/// workspace until branch cleanup removes it").
///
/// The session is a real one: `ah claude` launches it (so this machine's
/// daemon knows it and its workspace, which `ah session run` needs) and it
/// ends the normal way. `ah claude` never shows a post-record viewer (it
/// records without `--agent-activity-ui`), so the viewer comes from
/// `ah agent record --agent-activity-ui --session-id <session>` run in the
/// workspace, in a window of the same private tmux server: its agent (`sh`)
/// prints a line and exits, and the recorder then shows its post-record
/// viewer, whose port is the one under test
/// (`agent_session_loop::build_viewer_session`). A click on the `Shell` chip
/// is a real mouse event: the attached client's terminal reports it to tmux,
/// which hands it to the viewer, read through the viewer's own input path.
/// The click is made in the viewer's native view (F4 from the Agent Activity
/// view it starts in): the post-record viewer's Agent Activity view does not
/// ask the terminal for mouse reports (its terminal configuration keeps the
/// terminal's own selection, `record.rs`), so a terminal sends it no click.
///
/// Vacuity guard: before the click no terminal of the session exists; the
/// viewer shown is the post-record one (keyless chips `Shell  Editor`, no
/// leader caption, the recorded agent's output on screen); the terminal's
/// shell runs through `ah session run <session> --tty --` (the viewer's own
/// pane is in the workspace too, so the working directory alone would not
/// show that `ah session run` set it).
///
/// Falsifying mutation (verified once by hand, see the milestone): not
/// giving `build_viewer_session` the port leaves the row without a chip, and
/// the test fails waiting for it.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @spec specs/Session-Viewer-Status-Bar.md#svsb-areq13
/// @spec specs/TUI-PRD.md#twt-areq2
#[test]
fn e2e_workspace_tool_post_record_chip_opens_in_workspace() {
    let mut tools = Tools::launch(
        "e2e_workspace_tool_post_record_chip_opens_in_workspace",
        TERMINAL,
    );
    tools.end_the_session();
    let session = tools.session_id.clone();
    let workspace = tools.workspace.display().to_string();
    assert!(
        tools.tool_panes("terminal").is_empty(),
        "vacuity: no terminal of the session is open yet: {:#?}",
        tools.panes()
    );

    // The post-record viewer of the session, in its workspace.
    let script = tools.base.join("scripts").join("post-record.sh");
    write_script(
        &script,
        &format!(
            "cd {work}\n\
             {ah} agent record --agent-activity-ui --no-monitoring --session-id {session} \
             -- sh -c 'echo PR-AGENT-RAN' 2>>{stderr}\n\
             printf '\\r\\nPR-EXITED %s\\n' \"$?\"\n\
             exec sleep 600\n",
            work = shell_quote(&workspace),
            ah = shell_quote(&ah_bin().display().to_string()),
            session = shell_quote(&session),
            stderr = shell_quote(&tools.base.join("post-record.stderr").display().to_string()),
        ),
    );
    let viewer = tools.tmux_out(&[
        "new-window",
        "-P",
        "-F",
        "#{pane_id}",
        "-n",
        "post-record",
        "-c",
        &workspace,
        &format!("sh {}", shell_quote(&script.display().to_string())),
    ]);
    tools.log.note(&format!("post-record viewer pane {viewer}"));
    let screen = tools.wait_for_pane(
        &viewer,
        "the post-record viewer shows its chips",
        |screen| screen.contains("Shell  Editor") || screen.contains("PR-EXITED"),
    );
    assert!(
        !screen.contains("PR-EXITED") && !screen.contains(LEADER_CAPTION),
        "vacuity: the post-record viewer (keyless chips, no leader) is shown:\n{screen}\n{}\nlog: {}",
        std::fs::read_to_string(tools.base.join("post-record.stderr")).unwrap_or_default(),
        tools.log.path().display()
    );

    // The native view, which takes the mouse; its row carries the chips too.
    let viewer_for_focus = viewer.clone();
    tools.wait_for_panes("the post-record viewer's window is shown", |panes| {
        panes.iter().any(|row| row.pane == viewer_for_focus && row.focused)
    });
    // A viewer that has just drawn its first frame may not read keys yet, so
    // F4 is pressed again (at most three times) while the Agent Activity view
    // is still shown; F4 only toggles, so it is pressed only while it shows.
    let native = |screen: &str| screen.contains("Shell  Editor") && !screen.contains("New Task");
    for attempt in 1..=3 {
        if native(&tools.capture(&viewer)) {
            break;
        }
        tools.press_in(&viewer, &["F4"]);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !native(&tools.capture(&viewer)) {
            std::thread::sleep(Duration::from_millis(200));
        }
        tools.log.note(&format!("F4 press {attempt}"));
    }
    tools.wait_for_pane(&viewer, "the post-record viewer's native view", native);

    // Click the `Shell` chip; a viewer that has just drawn may not read its
    // input yet, so a click that opened nothing is repeated (a repeated click
    // focuses the marked pane instead of opening another).
    for attempt in 1..=3 {
        tools.click_on(&viewer, "Shell  Editor");
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && tools.tool_panes("terminal").is_empty() {
            std::thread::sleep(Duration::from_millis(200));
        }
        if !tools.tool_panes("terminal").is_empty() {
            tools.log.note(&format!(
                "the chip opened the terminal after {attempt} click(s)"
            ));
            break;
        }
        tools.log.note(&format!("click {attempt} opened nothing yet"));
    }
    let panes = tools.wait_for_panes("the chip opens the terminal in the workspace", |panes| {
        panes.iter().any(|row| {
            row.marker == format!("{session}:terminal")
                && !row.dead
                && row.current_path == workspace
        })
    });
    let terminal: Vec<&PaneRow> =
        panes.iter().filter(|row| row.marker == format!("{session}:terminal")).collect();
    assert_eq!(terminal.len(), 1, "one terminal opened: {panes:#?}");
    assert_eq!(
        terminal[0].window_name,
        format!("ah-terminal-{session}"),
        "a window named after the session and the tool: {panes:#?}"
    );
    assert!(
        tools.runs_through_session_run(terminal[0].pid),
        "the terminal runs through `ah session run` (see {})",
        tools.log.path().display()
    );
}
