// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder ↔ daemon channel of a session launched from the CLI, measured
//! through the commands a person or an agent actually types.
//!
//! `specs/Auto-Daemonization.md` § "The two-process model" makes a foreground
//! agent's recorder the daemon's worker: worker → coordinator
//! "`TaskManagerMessage::SessionEvent` / `PtyData` / `PtyResize` /
//! `ExitStatus`", coordinator → worker "`TaskManagerMessage::InjectInput`,
//! `Signal`, …". Before this suite's fix none of that worked for an
//! `ah <agent>` launch:
//!
//! * the recorder opened the daemon's `task_manager_sock` with a raw session id
//!   the daemon's aggregator could not parse, so the connection was dropped and
//!   the recorder logged `Task manager socket read failed: early eof`;
//! * the aggregator discarded `PtyData` / `PtyResize`, so `/pty` and the
//!   terminal WebSocket had nothing to serve;
//! * the aggregator registered no route back to the recorder, so
//!   `ah session prompt` and typed input had nowhere to go — and
//!   `inject_bytes` reported success while dropping the bytes;
//! * `ah session attach` looked only for a recorder session socket, which a
//!   direct launch does not serve, and answered "No session … here or in your
//!   fleet" on the machine running it;
//! * `ah session view` panicked outside a git repository and, when it could
//!   not reach the session, opened an empty viewer instead of saying so.
//!
//! The agent is a deterministic shell script behind the production
//! `AH_CLAUDE_BINARY` override (the `session_forks_itself.rs` set-up): it
//! prints a marker, then records every line its terminal delivers to it. No
//! LLM, no credentials, no network.
//!
//! These are integration tests (`crates/ah-cli/tests`), which PR CI's
//! `cargo nextest --lib` does not run.
//!
//! @tag ah-cli
//! @tag cli

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine as _;

#[path = "common/private_tmux.rs"]
mod private_tmux;

/// A launch stands up a recorder and (the first time) a daemon. Generous, for
/// a loaded host; the waits below poll and return as soon as the fact holds.
const DEADLINE: Duration = Duration::from_secs(120);

/// What the agent prints first, so a follower has something to replay.
const READY_MARKER: &str = "agent-ready-marker-41c9";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// One launch's scaffolding: a private `AH_HOME` and daemon identity, a
/// working copy, and the files the fake agent writes its observations to.
struct Fixture {
    root: tempfile::TempDir,
    ah_home: PathBuf,
    work: PathBuf,
    /// Not a repository: where `ah session view` is run from.
    elsewhere: PathBuf,
    bin: PathBuf,
    sockets: PathBuf,
    runtime: PathBuf,
    session_ids: PathBuf,
    received: PathBuf,
    log: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        // Short and under /tmp: Unix socket paths are bounded at 108 bytes.
        let root = tempfile::Builder::new().prefix("ah-rdc-").tempdir_in("/tmp").expect("tempdir");
        let ah_home = root.path().join("h");
        let work = root.path().join("work");
        let elsewhere = root.path().join("elsewhere");
        let bin = root.path().join("bin");
        let sockets = root.path().join("s");
        let runtime = root.path().join("r");
        for dir in [&ah_home, &work, &elsewhere, &bin, &sockets, &runtime] {
            std::fs::create_dir_all(dir).expect("create fixture directory");
        }
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["config", "user.email", "fixture@test.invalid"]);
        git(&work, &["config", "user.name", "Fixture"]);
        git(&work, &["config", "commit.gpgsign", "false"]);
        std::fs::write(work.join("subject.txt"), "base\n").expect("seed the subject");
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-qm", "base"]);

        // Outside the tempdir, so it survives a failure (AGENTS.md: every test
        // writes a unique log and a failure names it).
        let log_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("recorder-daemon-channel");
        std::fs::create_dir_all(&log_dir).expect("create log dir");
        let log = log_dir.join(format!("{name}-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&log);

        let fixture = Self {
            session_ids: root.path().join("session-ids"),
            received: root.path().join("received"),
            root,
            ah_home,
            work,
            elsewhere,
            bin,
            sockets,
            runtime,
            log,
        };
        fixture.write_fake_agent();
        fixture
    }

    /// The stand-in agent: answer the catalog's `--version` probe, record the
    /// session it was launched as, print the marker on a screenful of lines
    /// (so a viewer scrolled to any position shows it), then append every line
    /// its terminal delivers to [`Fixture::received`] until it reads `QUIT`.
    /// A watchdog bounds its life so a failed cell cannot leak it.
    ///
    /// Like Claude Code it enables bracketed paste and reports its turn
    /// boundaries through the recorder's activity hook (the
    /// `ah agent fs snapshot --activity` command Claude Code's `Stop` and
    /// `UserPromptSubmit` hooks run): its turn ends when it waits for a line,
    /// and starts when it reads one. A delivered prompt is typed only at that
    /// boundary (`specs/Session-Lifecycle.md` § Unified Delivery). The paste
    /// markers a line arrives in are not part of it.
    fn write_fake_agent(&self) {
        let path = self.bin.join("claude");
        ah_test_process_tree::write_executable(
            &path,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac\n\
                 printf '%s\\n' \"$AH_SESSION_ID\" >> {ids}\n\
                 ( sleep 150; kill $$ 2>/dev/null ) &\n\
                 hook() {{ [ -n \"$AH_RECORDER_IPC_SOCKET\" ] && \"${{AH_BIN:-ah}}\" agent fs snapshot \
                 --recorder-socket \"$AH_RECORDER_IPC_SOCKET\" --activity \"$1\" >/dev/null 2>&1; }}\n\
                 printf '\\033[?2004h'\n\
                 i=0; while [ $i -lt 40 ]; do printf '%s %s\\n' {marker} $i; i=$((i+1)); done\n\
                 hook awaiting-input\n\
                 while IFS= read -r raw; do\n\
                 line=$(printf '%s' \"$raw\" | sed 's/\\x1b\\[20[01]~//g')\n\
                 hook resumed\n\
                 printf '%s\\n' \"$line\" >> {received}\n\
                 printf 'agent-got:%s\\n' \"$line\"\n\
                 [ \"$line\" = QUIT ] && exit 0\n\
                 hook awaiting-input\n\
                 done\n",
                ids = self.session_ids.display(),
                marker = READY_MARKER,
                received = self.received.display(),
            ),
        )
        .expect("write the fake agent");
    }

    /// An `ah` invocation bound to this fixture's daemon and nothing else.
    fn ah(&self, cwd: &Path) -> Command {
        let mut command = Command::new(ah_bin());
        self.apply_env(&mut command);
        command.current_dir(cwd).stdin(Stdio::null());
        command
    }

    fn apply_env(&self, command: &mut Command) {
        for (key, value) in self.environment() {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
    }

    /// What every `ah` of this fixture runs with: `Some` is set, `None` is
    /// removed. One list, so a command run from a shell script in a tmux
    /// pane gets exactly what a spawned [`Command`] does.
    fn environment(&self) -> Vec<(&'static str, Option<std::ffi::OsString>)> {
        let set = |path: &Path| Some(path.as_os_str().to_os_string());
        vec![
            ("HOME", set(self.root.path())),
            ("AH_HOME", set(&self.ah_home)),
            // The build under test, not whatever `ah` the environment names:
            // `AH_BIN` picks the binary a launch starts as the daemon
            // (`ah_cli::daemon::identity_executable`), and a run inside a
            // developer's agent session inherits the installed one, so the
            // daemon under test was not this build.
            ("AH_BIN", set(&ah_bin())),
            ("AH_CLAUDE_BINARY", set(&self.bin.join("claude"))),
            ("AH_LOG_FILE", set(&self.log)),
            (
                "RUST_LOG",
                Some("ah_cli=debug,ah_tui=debug,ah_server=debug".into()),
            ),
            ("XDG_RUNTIME_DIR", set(&self.runtime)),
            // Workspaces the daemon prepares for this fixture's sessions (a
            // delivered prompt's resume workspace among them) stay in it.
            ("XDG_CACHE_HOME", set(&self.root.path().join("cache"))),
            (
                "AH_CACHE_HOME",
                set(&self.root.path().join("cache").join("ah")),
            ),
            // Repointed rather than removed, for the reasons
            // `session_forks_itself.rs` measured: the suite exports a shared
            // daemon identity, and inheriting it adopts a daemon this fixture
            // does not own.
            ("AH_SOCKET_DIR", set(&self.sockets)),
            (
                "AH_DAEMON_DB_PATH",
                set(&self.ah_home.join("daemon.sqlite")),
            ),
            ("AH_DAEMON_PID_FILE", set(&self.ah_home.join("server.pid"))),
            (
                "AH_DAEMON_CONTROL_SOCK",
                set(&self.ah_home.join("daemon.sock")),
            ),
            // The launch's sudo and egress settings are its flags': nothing
            // the developer's environment or configuration holds.
            ("XDG_CONFIG_HOME", set(&self.root.path().join("config"))),
            ("AH_SUDO_ALLOWED_COMMANDS", None),
            ("AH_SUDO_ALLOW_DYNAMIC", None),
            ("AH_SUDO_RUN_AS", None),
            ("AH_SUDO_KEEPALIVE_SECS", None),
            ("AH_SUDO_CONFIG_JSON", None),
            ("AH_SUDO_USE_DAEMON", None),
            ("AH_NET_AUTO_APPROVE_DOMAINS", None),
            ("AH_SESSION_ID", None),
            ("AH_DETACH_AGENTS", None),
            ("AH_TASK_MANAGER_SOCKET", None),
            ("AH_RECORDINGS_DIR", None),
            ("AH_RECORD_OUT_FILE", None),
            ("AH_REMOTE_SERVER", None),
            ("AH_REST_BASE_URL", None),
            ("AH_API_BASE_URL", None),
            ("IN_AGENT_SHELL", None),
            // A viewer in a tmux pane must not take this suite's private
            // server for the user's multiplexer.
            ("TMUX", None),
            ("TMUX_PANE", None),
        ]
    }

    /// [`Self::environment`] as POSIX shell statements, for a script run in a
    /// tmux pane (whose shell otherwise inherits the tmux server's
    /// environment).
    fn environment_script(&self) -> String {
        self.environment()
            .into_iter()
            .map(|(key, value)| match value {
                Some(value) => format!(
                    "export {key}={}\n",
                    private_tmux::shell_quote(&value.to_string_lossy())
                ),
                None => format!("unset {key}\n"),
            })
            .collect()
    }

    /// The launch flags every cell shares: unsandboxed, in place, no viewer.
    fn launch(&self, extra: &[&str]) -> Command {
        let mut command = self.ah(&self.work);
        command
            .arg("claude")
            .args(extra)
            .args([
                "--no-viewer",
                "--no-sandbox",
                "--working-copy",
                "in-place",
                "--cwd",
            ])
            .arg(&self.work)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// The session id the agent itself was launched as.
    fn wait_for_session_id(&self) -> String {
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Some(id) = std::fs::read_to_string(&self.session_ids)
                .ok()
                .and_then(|text| text.lines().next().map(str::to_string))
                .filter(|id| !id.is_empty())
            {
                return id;
            }
            assert!(
                Instant::now() < deadline,
                "the fake agent never started; launch log: {}",
                self.log.display()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn wait_for_received(&self, needle: &str, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            let text = std::fs::read_to_string(&self.received).unwrap_or_default();
            if text.lines().any(|line| line.trim_end_matches('\r') == needle)
                || Instant::now() >= deadline
            {
                return text;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// What the agent recorded once a line of it contains `needle` (or
    /// `timeout` passed).
    fn wait_for_received_containing(&self, needle: &str, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            let text = std::fs::read_to_string(&self.received).unwrap_or_default();
            if text.contains(needle) || Instant::now() >= deadline {
                return text;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The daemon's REST origin, from the PID file this fixture pinned.
    fn rest_origin(&self) -> String {
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Some(origin) = std::fs::read_to_string(self.ah_home.join("server.pid"))
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .and_then(|pid| {
                    let rest = pid.get("rest")?;
                    Some(format!(
                        "http://{}:{}",
                        rest.get("host")?.as_str()?,
                        rest.get("port")?.as_u64()?
                    ))
                })
            {
                return origin;
            }
            assert!(
                Instant::now() < deadline,
                "the daemon never advertised REST"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Run `argv` (an `ah` invocation) under `script(1)`, so it has the
    /// terminal `ah session attach` / `view` require, feeding `input` to it and
    /// collecting what it drew until `needle` appears or `timeout` elapses.
    ///
    /// `script` gives its pty the size of its own stdin, which is a pipe here:
    /// 0x0. `size` sets a real one first; `None` keeps the 0x0 a just-opened
    /// pty can report.
    fn run_in_terminal(
        &self,
        cwd: &Path,
        argv: &[&str],
        size: Option<(u16, u16)>,
        input: Option<(&str, Duration)>,
        needle: &str,
        timeout: Duration,
    ) -> String {
        let transcript = self.root.path().join(format!("terminal-{}.txt", argv.join("-")));
        let _ = std::fs::remove_file(&transcript);
        let invocation = std::iter::once(ah_bin().display().to_string())
            .chain(argv.iter().map(|arg| arg.to_string()))
            .map(|arg| format!("'{}'", arg.replace('\'', "'\\''")))
            .collect::<Vec<_>>()
            .join(" ");
        let shell_line = match size {
            Some((cols, rows)) => format!("stty cols {cols} rows {rows}; exec {invocation}"),
            None => format!("exec {invocation}"),
        };
        let mut command = Command::new("script");
        self.apply_env(&mut command);
        command
            .args(["-q", "-f", "-e", "-c", &shell_line])
            .arg(&transcript)
            .current_dir(cwd)
            .env("TERM", "xterm-256color")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = command.spawn().expect("spawn script(1)");
        let mut stdin = child.stdin.take();
        let started = Instant::now();
        let mut sent = false;
        let deadline = started + timeout;
        let text = loop {
            if let (Some((line, after)), false) = (input, sent) {
                if started.elapsed() >= after {
                    use std::io::Write as _;
                    if let Some(stdin) = stdin.as_mut() {
                        let _ = stdin.write_all(line.as_bytes());
                        let _ = stdin.flush();
                    }
                    sent = true;
                }
            }
            let text = std::fs::read(&transcript)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default();
            if (text.contains(needle) && (input.is_none() || sent))
                || Instant::now() >= deadline
                || matches!(child.try_wait(), Ok(Some(_)))
            {
                break text;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        // Give typed input a moment to travel before the attachment is torn
        // down; closing it detaches without affecting the session.
        if input.is_some() {
            std::thread::sleep(Duration::from_secs(1));
        }
        drop(stdin);
        kill(&mut child);
        let after = std::fs::read(&transcript)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or(text);
        after
    }

    /// Stop whatever daemon this fixture started, and wait for it to exit:
    /// a daemon still shutting down writes into the fixture directory after
    /// the tempdir is removed and leaks it.
    fn stop_daemon(&self) {
        let Some(pid) = std::fs::read_to_string(self.ah_home.join("server.pid"))
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|pid| pid.get("pid").and_then(serde_json::Value::as_i64))
        else {
            return;
        };
        let signal = |args: &[&str]| {
            Command::new("kill")
                .args(args)
                .arg(pid.to_string())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        };
        signal(&[]);
        let deadline = Instant::now() + Duration::from_secs(10);
        while signal(&["-0"]) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        if signal(&["-0"]) {
            signal(&["-9"]);
        }
    }

    fn log_ref(&self) -> String {
        let size = std::fs::metadata(&self.log).map(|meta| meta.len()).unwrap_or(0);
        format!("{} ({size} bytes)", self.log.display())
    }
}

fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .reliable_output()
        .unwrap_or_else(|error| panic!("spawn git {args:?}: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Read `GET /sessions/{id}/pty` until `needle` appears in the decoded
/// terminal bytes or `timeout` passes, and return what was decoded.
fn read_pty(origin: &str, session_id: &str, needle: &str, timeout: Duration) -> String {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async move {
        let url = format!("{origin}/api/v1/sessions/{session_id}/pty");
        let deadline = tokio::time::Instant::now() + timeout;
        let mut decoded = Vec::<u8>::new();
        let mut last = String::new();
        while tokio::time::Instant::now() < deadline {
            let mut response = match reqwest::get(&url).await {
                Ok(response) if response.status().is_success() => response,
                Ok(response) => {
                    last = format!("{}", response.status());
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
                Err(error) => {
                    last = error.to_string();
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            let mut pending = String::new();
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                let Ok(Ok(Some(chunk))) = tokio::time::timeout(remaining, response.chunk()).await
                else {
                    break;
                };
                pending.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(newline) = pending.find('\n') {
                    let line: String = pending.drain(..=newline).collect();
                    let Some(data) = line.trim_end().strip_prefix("data:") else {
                        continue;
                    };
                    let Ok(event) = serde_json::from_str::<serde_json::Value>(data.trim()) else {
                        continue;
                    };
                    if event["type"] == "terminal" {
                        if let Some(bytes) = event["data"].as_str().and_then(|b64| {
                            base64::engine::general_purpose::STANDARD.decode(b64).ok()
                        }) {
                            decoded.extend_from_slice(&bytes);
                        }
                    }
                }
                if String::from_utf8_lossy(&decoded).contains(needle) {
                    return String::from_utf8_lossy(&decoded).into_owned();
                }
            }
            break;
        }
        format!(
            "{}<last response: {last}>",
            String::from_utf8_lossy(&decoded)
        )
    })
}

/// Resolve `ah session view`'s transport with no session socket and the
/// daemon as the terminal server, follow it, and return what reached the
/// viewer's PTY channel by the time `needle` arrived (or 20 s passed).
fn follow_through_daemon(session_id: &str, origin: &str, needle: &str) -> String {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let session_id = session_id.to_string();
    let origin = origin.to_string();
    let (pty_tx, pty_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
    let (_keystroke_tx, keystroke_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let (floor_tx, _floor_rx) = crossbeam_channel::unbounded::<u64>();
    let resolved = runtime.block_on(ah_cli::session_cmd::resolve_session_view_stream(
        &session_id,
        None,
        None,
        false,
        None,
        Some(origin),
    ));
    let (stream, transport) = match resolved {
        Ok(resolved) => resolved,
        Err(error) => return format!("<resolve failed: {error:#}>"),
    };
    let follower = std::thread::spawn(move || {
        runtime.block_on(async move {
            let _ = tokio::time::timeout(
                Duration::from_secs(20),
                ah_cli::session_cmd::follow_session_view_stream(
                    stream,
                    transport,
                    ah_cli::show_execution::PredictionMode::Never,
                    Duration::from_millis(15),
                    ah_cli::session_cmd::SessionViewChannels {
                        pty_tx,
                        keystroke_rx,
                        backlog_floor_tx: floor_tx,
                        updates_tx: None,
                    },
                ),
            )
            .await;
        })
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        match pty_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(bytes) => {
                seen.extend_from_slice(&bytes);
                if String::from_utf8_lossy(&seen).contains(needle) {
                    break;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    drop(pty_rx);
    drop(follower);
    String::from_utf8_lossy(&seen).into_owned()
}

/// The key the viewer's footer offers for the Native ⇄ Agent Activity switch
/// (`<key> Switch to <destination>`), as a tmux key name. Read off the screen
/// rather than hard-coded, so the test follows the resolved
/// `keys:toggle-agent-activity-ui` binding (`specs/ah-agent-record.md`
/// §6.0.2: the affordance "is prefixed with the resolved key hint").
fn switch_key(screen: &str, destination: &str) -> Option<String> {
    let label = format!("Switch to {destination}");
    let line = screen.lines().find(|line| line.contains(&label))?;
    let before = &line[..line.find(&label)?];
    let key = before.split_whitespace().last()?;
    // `Ctrl+X` is `C-x` to tmux; function keys and plain keys are spelled the
    // same by both.
    Some(match key.strip_prefix("Ctrl+") {
        Some(rest) => format!("C-{}", rest.to_lowercase()),
        None => key.to_string(),
    })
}

/// `ah session view <id> --server <daemon>` of a running `ah claude` session
/// (the fleet's `ai --ah-lite` launch: unsandboxed, in place, no snapshots,
/// the host home), in a 140x40 terminal of a private tmux server.
///
/// `specs/CLI/session.md` § "ah session view": the native viewer's byte
/// source is the follower, "so live output is inherent". `specs/ah-agent-record.md`
/// §6.0.2: the Agent Activity view "catches up by reconstructing the timeline
/// from the recorded session events ..., then follows live", and its footer
/// names the recorded agent (`<key> Switch to Claude TUI`).
///
/// `issues/2026-10-12-session-view-never-paints-follower-output.org`: the
/// native view drew an empty terminal box under a `New Task` composer and
/// never painted the session's output, and the Activity view was an empty
/// `mock-agent session` offering `Switch to Native TUI` (drawn as
/// `Switch to Na ive TUI`).
#[test]
fn session_view_paints_the_terminal_and_catches_up_the_activity_view() {
    assert!(
        private_tmux::tmux_available(),
        "this test drives the viewer in a private tmux server; tmux is required"
    );
    let fixture = Fixture::new("view-paints");
    let mut launch = fixture
        .launch(&["--fs-snapshots", "disable", "--home-isolation", "host"])
        .spawn()
        .expect("spawn ah claude");
    let session_id = fixture.wait_for_session_id();
    let origin = fixture.rest_origin();
    let streaming = read_pty(&origin, &session_id, READY_MARKER, Duration::from_secs(60));
    let prompt = |text: &str| {
        fixture
            .ah(&fixture.elsewhere)
            .args(["session", "prompt", &session_id, text])
            .reliable_output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    };

    // Recorded before the viewer opens: the Activity view must catch up to it
    // from the session's history.
    const HISTORY: &str = "history-prompt-7d21";
    let history_delivered = prompt(HISTORY);
    fixture.wait_for_received(HISTORY, Duration::from_secs(20));

    // The pane's primary screen holds the shell's output when the viewer
    // takes over the alternate screen; here every cell of it is
    // `SHELL_GLYPH`, so any cell the Activity view (on the primary screen)
    // leaves undrawn after the switch shows up as one.
    const SHELL_GLYPH: char = '¤';
    let shell_line = SHELL_GLYPH.to_string().repeat(139);
    let script = format!(
        "{env}cd {cwd}\nfor _ in $(seq 40); do echo '{shell_line}'; done\n\
         exec {ah} session view {id} --server {origin}\n",
        env = fixture.environment_script(),
        cwd = private_tmux::shell_quote(&fixture.elsewhere.display().to_string()),
        ah = private_tmux::shell_quote(&ah_bin().display().to_string()),
        id = private_tmux::shell_quote(&session_id),
        origin = private_tmux::shell_quote(&origin),
    );
    let tmux = private_tmux::PrivateTmux::start(
        &fixture.root.path().join("tmux"),
        "view",
        &script,
        140,
        40,
    );
    let wait = |done: &dyn Fn(&str) -> bool| tmux.wait_until(Duration::from_secs(60), |_| {}, done);

    // (a) The native view paints the session's terminal and follows it: a
    // line typed into it reaches the agent, whose answer is painted. Typed
    // keys record no session event, so the Activity view sees only the two
    // prompts. (Two on purpose: measured with a plain `curl` of `/events`, a
    // session's third and later prompts are recorded in its history but not
    // broadcast live.)
    let last_marker = format!("{READY_MARKER} 39");
    let native_painted = wait(&|screen: &str| screen.contains(&last_marker));
    const TYPED: &str = "typed-in-view-3b8e";
    tmux.type_text(TYPED);
    tmux.keys(&["Enter"]);
    let native_followed = wait(&|screen: &str| screen.contains(&format!("agent-got:{TYPED}")));

    // (b) The switch shows the Agent Activity view, caught up from history.
    let to_activity = switch_key(
        native_followed.as_ref().unwrap_or_else(|screen| screen),
        "AH TUI",
    );
    if let Some(key) = &to_activity {
        tmux.keys(&[key]);
    }
    let activity_caught_up =
        wait(&|screen: &str| screen.contains("Agent Activity") && screen.contains(HISTORY));
    // ... and follows events recorded while it is shown.
    const LIVE_EVENT: &str = "activity-live-c4a9";
    let event_delivered = prompt(LIVE_EVENT);
    let activity_followed = wait(&|screen: &str| screen.contains(LIVE_EVENT));
    let activity_screen = activity_followed.clone().unwrap_or_else(|screen| screen);

    // (d) Switching back shows the terminal, which kept following while
    // hidden.
    let to_native = switch_key(&activity_screen, "Claude TUI");
    if let Some(key) = &to_native {
        tmux.keys(&[key]);
    }
    let native_again = wait(&|screen: &str| {
        screen.contains(&format!("agent-got:{LIVE_EVENT}")) && screen.contains("Switch to AH TUI")
    });

    drop(tmux);
    let _ = prompt("QUIT");
    kill(&mut launch);
    fixture.stop_daemon();

    assert!(
        streaming.contains(READY_MARKER),
        "precondition: the daemon must stream the session's terminal; got {streaming:?}; \
         log: {}",
        fixture.log_ref()
    );
    assert!(
        history_delivered && event_delivered,
        "precondition: `ah session prompt` must deliver (history {history_delivered}, \
         activity {event_delivered}); log: {}",
        fixture.log_ref()
    );
    let native_painted = native_painted.unwrap_or_else(|screen| {
        panic!(
            "(a) the native view must paint the session's terminal output ({last_marker:?}); \
             screen:\n{screen}\nlog: {}",
            fixture.log_ref()
        )
    });
    assert!(
        !native_painted.contains("New Task"),
        "(a) the native view of a live session shows its terminal, not a task composer; \
         screen:\n{native_painted}"
    );
    native_followed.unwrap_or_else(|screen| {
        panic!(
            "(a) the native view must follow output the session prints after it opened; \
             screen:\n{screen}\nlog: {}",
            fixture.log_ref()
        )
    });
    let to_activity = to_activity.expect("(b) the native footer must offer `Switch to AH TUI`");
    let activity = activity_caught_up.unwrap_or_else(|screen| {
        panic!(
            "(b) after {to_activity} the Agent Activity view must show the session's recorded \
             events ({HISTORY:?}); screen:\n{screen}\nlog: {}",
            fixture.log_ref()
        )
    });
    activity_followed.unwrap_or_else(|screen| {
        panic!(
            "(b) the Agent Activity view must follow events recorded after it opened \
             ({LIVE_EVENT:?}); screen:\n{screen}\nlog: {}",
            fixture.log_ref()
        )
    });
    // (c) The Activity view names the session's agent, in its title and in
    // the footer's switch affordance (every glyph of it drawn).
    let title = activity
        .lines()
        .find(|line| line.contains("Agent Activity"))
        .unwrap_or_default();
    assert!(
        title.contains("Claude") && !activity.contains("mock-agent session"),
        "(c) the Agent Activity title must name the session's agent; title line: {title:?}"
    );
    assert!(
        activity_screen.contains("Switch to Claude TUI")
            && !activity_screen.contains("Switch to Native TUI"),
        "(c) the Agent Activity footer must offer `Switch to Claude TUI`; screen:\n\
         {activity_screen}"
    );
    assert!(
        !activity_screen.contains(SHELL_GLYPH),
        "(c) the switch must draw the whole Agent Activity frame: cells showing the primary \
         screen's old content ({SHELL_GLYPH:?}) were left undrawn; screen:\n{activity_screen}"
    );
    to_native.expect("(d) the Activity footer must offer the switch back");
    native_again.unwrap_or_else(|screen| {
        panic!(
            "(d) switching back must show the terminal, followed while hidden \
             (agent-got:{LIVE_EVENT}); screen:\n{screen}\nlog: {}",
            fixture.log_ref()
        )
    });
}

/// A session launched in the foreground of a terminal (`ah claude`, no
/// `--detach`): its terminal reaches the daemon's `/pty`, a read-only
/// `ah session attach` on the same machine finds and follows it, a
/// read-write one types into it, and `ah session view` run from outside any
/// repository follows it rather than panicking.
#[test]
fn a_foreground_launch_is_streamed_attached_typed_into_and_viewed() {
    let fixture = Fixture::new("foreground");
    let mut launch = fixture.launch(&[]).spawn().expect("spawn ah claude");
    let session_id = fixture.wait_for_session_id();
    let origin = fixture.rest_origin();

    // R1 + R2: the recorder's terminal reaches the daemon's follower stream.
    let pty = read_pty(&origin, &session_id, READY_MARKER, Duration::from_secs(30));

    // R5: attach finds the session through this machine's daemon, and its
    // replayed backlog paints what the agent printed.
    let read_only = fixture.run_in_terminal(
        &fixture.work,
        &["session", "attach", "--read-only", &session_id],
        Some((120, 40)),
        None,
        READY_MARKER,
        Duration::from_secs(30),
    );

    // R3 through attach: a read-write attachment's keystrokes reach the PTY
    // (`TaskController::inject_bytes` → the aggregator-registered recorder).
    let typed = "typed-through-attach";
    let read_write = fixture.run_in_terminal(
        &fixture.work,
        &["session", "attach", &session_id],
        Some((120, 40)),
        Some((&format!("{typed}\r"), Duration::from_secs(3))),
        &format!("agent-got:{typed}"),
        Duration::from_secs(30),
    );
    let received = fixture.wait_for_received(typed, Duration::from_secs(10));

    // R6, the follower half of `ah session view`, driven through the same
    // library entry points `handle_session_view` uses: no session socket
    // exists, so the transport must be the daemon's terminal WebSocket, and
    // what reaches the viewer's channel is the session's terminal.
    let followed = follow_through_daemon(&session_id, &origin, READY_MARKER);

    // R6: view from a directory that is no repository at all — once in a
    // real-sized terminal, where it must follow the session, and once in the
    // 0x0 pty a terminal can report before it is sized, where it must at least
    // not panic.
    let view = fixture.run_in_terminal(
        &fixture.elsewhere,
        &["session", "view", &session_id],
        Some((120, 40)),
        None,
        READY_MARKER,
        Duration::from_secs(30),
    );
    // A session nothing can reach must be an error the user reads, not an
    // empty viewer that looks like a quiet session.
    let unreachable_view = fixture.run_in_terminal(
        &fixture.elsewhere,
        &["session", "view", "00000000-0000-4000-8000-00000000dead"],
        Some((120, 40)),
        None,
        "cannot view session",
        Duration::from_secs(20),
    );
    let unsized_view = fixture.run_in_terminal(
        &fixture.elsewhere,
        &["session", "view", &session_id],
        None,
        None,
        "panicked",
        Duration::from_secs(8),
    );

    kill(&mut launch);
    fixture.stop_daemon();

    assert!(
        pty.contains(READY_MARKER),
        "the daemon's /pty must stream a foreground launch's terminal; got {pty:?}; log: {}",
        fixture.log_ref()
    );
    assert!(
        read_only.contains(READY_MARKER) && !read_only.contains("No session"),
        "`ah session attach --read-only` must follow a session running on this machine; \
         terminal transcript: {read_only:?}; log: {}",
        fixture.log_ref()
    );
    assert!(
        received.lines().any(|line| line.trim_end_matches('\r') == typed),
        "keystrokes typed into `ah session attach` must reach the agent's terminal; agent \
         received {received:?}; attach transcript: {read_write:?}; log: {}",
        fixture.log_ref()
    );
    assert!(
        followed.contains(READY_MARKER),
        "the session-view follower must receive the session's terminal through the daemon; \
         got {followed:?}; log: {}",
        fixture.log_ref()
    );
    assert!(
        !view.contains("panicked") && !view.contains("Failed to create fallback VcsRepo"),
        "`ah session view` outside a repository must not panic; transcript: {view:?}"
    );
    assert!(
        !unsized_view.contains("panicked"),
        "`ah session view` in a terminal that reports 0x0 must not panic; transcript: \
         {unsized_view:?}"
    );
    // The viewer is open when its footer offers the switch (a live terminal
    // has no `Terminal (WxH)` frame). What it then PAINTS, and its Agent
    // Activity view, are
    // `session_view_paints_the_terminal_and_catches_up_the_activity_view`.
    assert!(
        view.contains("Switch to AH TUI") && !view.contains("cannot view session"),
        "`ah session view` must open its viewer over the session; transcript: {view:?}; \
         log: {}",
        fixture.log_ref()
    );
    assert!(
        unreachable_view.contains("cannot view session")
            && !unreachable_view.contains("Switch to AH TUI"),
        "`ah session view` of a session it cannot reach must fail with a reason instead of \
         opening an empty viewer; transcript: {unreachable_view:?}"
    );
}

/// A detached interactive launch (`ah claude --detach`, no prompt): its
/// terminal backlog reaches `/pty`, and `ah session prompt` is delivered to
/// the agent's terminal. `specs/Session-Lifecycle.md` § "Unified Delivery":
/// "The caller does not need to know whether an agent process is alive, or
/// which kind of launcher started it"; for a `Live` session without a
/// structured-prompt consumer the transport is "the **PTY that wraps the
/// session's TUI**, written as newline-terminated terminal input."
#[test]
fn a_detached_launch_streams_its_terminal_and_takes_a_prompt() {
    let fixture = Fixture::new("detached");
    let status = fixture.launch(&["--detach"]).status().expect("run ah claude --detach");
    assert!(
        status.success(),
        "ah claude --detach failed; log: {}",
        fixture.log_ref()
    );
    let session_id = fixture.wait_for_session_id();
    let origin = fixture.rest_origin();

    let pty = read_pty(&origin, &session_id, READY_MARKER, Duration::from_secs(30));

    let prompt = fixture
        .ah(&fixture.work)
        .args(["--json", "session", "prompt", &session_id, "hello-steer"])
        .reliable_output()
        .expect("run ah session prompt");
    let received = fixture.wait_for_received("hello-steer", Duration::from_secs(15));
    let replay = read_pty(
        &origin,
        &session_id,
        "agent-got:hello-steer",
        Duration::from_secs(15),
    );

    // End the agent through the same route, then the daemon.
    let _ = fixture
        .ah(&fixture.work)
        .args(["session", "prompt", &session_id, "QUIT"])
        .reliable_output();
    fixture.wait_for_received("QUIT", Duration::from_secs(10));
    // The detached child settles its session (row, report) after the agent
    // exits and removes its run's owner marker last; stopping before that
    // would leave it writing into a removed fixture.
    let owner_marker = fixture
        .ah_home
        .join("detached-runs")
        .join(&session_id)
        .join("ah-review-run.owner");
    let settled_by = Instant::now() + Duration::from_secs(30);
    while owner_marker.exists() && Instant::now() < settled_by {
        std::thread::sleep(Duration::from_millis(100));
    }
    fixture.stop_daemon();

    assert!(
        pty.contains(READY_MARKER),
        "the daemon's /pty must replay a detached launch's terminal backlog; got {pty:?}; \
         log: {}",
        fixture.log_ref()
    );
    let prompt_stdout = String::from_utf8_lossy(&prompt.stdout);
    assert!(
        prompt.status.success(),
        "`ah session prompt` must be delivered to a live detached session; status {:?}\n\
         stdout: {prompt_stdout}\nstderr: {}\nlog: {}",
        prompt.status.code(),
        String::from_utf8_lossy(&prompt.stderr),
        fixture.log_ref()
    );
    assert!(
        prompt_stdout.contains("delivered"),
        "the prompt must be reported delivered; stdout: {prompt_stdout}"
    );
    assert!(
        received.lines().any(|line| line.trim_end_matches('\r') == "hello-steer"),
        "the prompt's bytes must reach the agent's terminal; agent received {received:?}; \
         log: {}",
        fixture.log_ref()
    );
    assert!(
        replay.contains("agent-got:hello-steer"),
        "the agent's reaction to the prompt must reach /pty live; got {replay:?}"
    );
}

/// The defect agent-upgrades found on a fleet lane (2026-12-08): `ah session
/// prompt` to a Claude Code session whose composer held an unsent note was
/// answered at once, while the text was typed after the note, in the same
/// composer, and never submitted. The server wrote the prompt and a carriage
/// return to the terminal raw, whatever the agent was doing.
///
/// Here the session's composer holds a draft when the prompt arrives. The
/// prompt must wait: nothing reaches the agent while the draft is there. When
/// the person submits the draft, the agent takes it as its own turn, and at
/// the boundary after it the recorder types the prompt as a turn of its own:
/// the agent reads exactly two lines, the draft and the prompt, never one
/// line holding both. `ah session prompt` returns only then, delivered, and a
/// retry of the same operation reports it processed, since the recorder saw
/// the turn it submitted start (`specs/Session-Lifecycle.md` § Unified
/// Delivery; `specs/REST-Service/API.md`, `promptStatus`).
#[test]
fn a_prompt_to_a_composer_holding_a_draft_waits_and_is_one_turn_of_its_own() {
    let fixture = Fixture::new("draft-then-prompt");
    let status = fixture.launch(&["--detach"]).status().expect("run ah claude --detach");
    assert!(
        status.success(),
        "ah claude --detach failed; log: {}",
        fixture.log_ref()
    );
    let session_id = fixture.wait_for_session_id();
    let origin = fixture.rest_origin();
    let _ = read_pty(&origin, &session_id, READY_MARKER, Duration::from_secs(30));

    // A person types a note into the agent's composer and does not submit it.
    let attach = |input: &str| {
        fixture.run_in_terminal(
            &fixture.work,
            &["session", "attach", &session_id],
            Some((100, 30)),
            Some((input, Duration::from_secs(2))),
            READY_MARKER,
            Duration::from_secs(20),
        )
    };
    let _ = attach("DRAFT-NOTE");

    // The prompt arrives while the draft is there.
    let prompt = fixture
        .ah(&fixture.work)
        .args(["--json", "session", "prompt", &session_id, "HUB-PROMPT"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start ah session prompt");
    std::thread::sleep(Duration::from_secs(5));
    let while_drafted = std::fs::read_to_string(&fixture.received).unwrap_or_default();

    // The person submits the note: its own turn, then the boundary after it.
    let _ = attach("\r");
    let prompt = ah_process_output::ReliableWaitWithOutput::reliable_wait_with_output(prompt)
        .expect("ah session prompt finishes");
    let received = fixture.wait_for_received("HUB-PROMPT", Duration::from_secs(30));
    let prompt_stdout = String::from_utf8_lossy(&prompt.stdout).into_owned();
    let response: serde_json::Value =
        serde_json::from_str(prompt_stdout.trim()).unwrap_or(serde_json::Value::Null);
    let operation_id = response["operationId"].as_str().unwrap_or_default().to_string();

    // The same operation again: the settled outcome, now processed, and the
    // agent is not handed it twice.
    std::thread::sleep(Duration::from_secs(2));
    let retry = fixture
        .ah(&fixture.work)
        .args([
            "--json",
            "session",
            "prompt",
            &session_id,
            "HUB-PROMPT",
            "--operation-id",
            &operation_id,
        ])
        .reliable_output()
        .expect("retry ah session prompt");
    let retry_response: serde_json::Value =
        serde_json::from_slice(&retry.stdout).unwrap_or(serde_json::Value::Null);
    std::thread::sleep(Duration::from_secs(2));
    let after_retry = std::fs::read_to_string(&fixture.received).unwrap_or_default();

    let _ = fixture
        .ah(&fixture.work)
        .args(["session", "prompt", &session_id, "QUIT"])
        .reliable_output();
    fixture.wait_for_received("QUIT", Duration::from_secs(30));
    let owner_marker = fixture
        .ah_home
        .join("detached-runs")
        .join(&session_id)
        .join("ah-review-run.owner");
    let settled_by = Instant::now() + Duration::from_secs(30);
    while owner_marker.exists() && Instant::now() < settled_by {
        std::thread::sleep(Duration::from_millis(100));
    }
    fixture.stop_daemon();

    assert!(
        !while_drafted.contains("HUB-PROMPT"),
        "the prompt reached the agent while its composer held a draft; the agent read \
         {while_drafted:?}; log: {}",
        fixture.log_ref()
    );
    let lines: Vec<&str> = received
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(
        lines,
        vec!["DRAFT-NOTE", "HUB-PROMPT"],
        "the draft and the prompt must be two turns, the prompt exactly once and never \
         appended to the draft; prompt stdout: {prompt_stdout}; stderr: {}; log: {}",
        String::from_utf8_lossy(&prompt.stderr),
        fixture.log_ref()
    );
    assert!(prompt.status.success(), "prompt failed: {prompt_stdout}");
    assert_eq!(response["deliveryState"], "delivered", "{prompt_stdout}");
    assert!(
        matches!(
            response["promptStatus"].as_str(),
            Some("delivered" | "processed")
        ),
        "the prompt is reported delivered: {prompt_stdout}"
    );
    assert_eq!(
        retry_response["promptStatus"],
        "processed",
        "the recorder saw the prompt's turn start; retry stdout: {}",
        String::from_utf8_lossy(&retry.stdout)
    );
    assert_eq!(
        after_retry
            .lines()
            .filter(|line| line.trim_end_matches('\r') == "HUB-PROMPT")
            .count(),
        1,
        "a retried operation is never typed twice: {after_retry:?}"
    );
}

/// The blocking finding of the review of this channel: the daemon's
/// `task_manager_sock` is handed to every agent (`AH_TASK_MANAGER_SOCKET` is
/// propagated into the sandbox, because agents stream their own events and
/// subscribe to prompts through it), and a `RegisterRecorderControl` naming a
/// session used to make the connection that session's recorder. So the agent
/// of one session could take over another session's input — `ah session
/// prompt` and keystrokes routed to it — and write into its terminal.
///
/// Here session B is launched, then session A, whose agent does exactly that
/// against B on every task-manager socket it can find — the one in its
/// environment, the daemon's `task-manager*.sock` and every executor
/// `tm-*.sock`: it registers as B's recorder (with a capability of its own),
/// sends terminal output for B, and holds the connection open. Every attempt
/// must be refused, B's prompt must still reach B's agent, and nothing A sent
/// may appear in B's terminal.
///
/// The agents run unsandboxed (`--no-sandbox`, like every cell here), so what
/// refuses A here is the rule that a live recorder is only replaced by itself.
/// A sandboxed agent is refused whatever it presents; that is
/// `recorder_control_sandboxed_attacker.rs`.
#[test]
fn another_sessions_agent_cannot_register_as_a_sessions_recorder() {
    let fixture = Fixture::new("hijack");
    let status = fixture.launch(&["--detach"]).status().expect("run ah claude --detach");
    assert!(
        status.success(),
        "launching B failed; log: {}",
        fixture.log_ref()
    );
    let victim = fixture.wait_for_session_id();
    let origin = fixture.rest_origin();
    let ready = read_pty(&origin, &victim, READY_MARKER, Duration::from_secs(30));
    assert!(
        ready.contains(READY_MARKER),
        "B must be streaming before the attempt; got {ready:?}; log: {}",
        fixture.log_ref()
    );

    // What A's agent sends: a registration as B's recorder, then output for
    // B's terminal.
    const SPOOFED: &str = "spoofed-by-another-session-5c1e";
    let intruder = ah_core::recorder_control::RecorderControlCapability::mint();
    let mut frames = ah_core::task_manager_wire::TaskManagerMessage::RegisterRecorderControl(
        ah_core::task_manager_wire::RegisterRecorderControlPayload::new(
            &victim,
            Some(&fixture.root.path().join("intruder.sock")),
            &intruder,
        ),
    )
    .to_length_prefixed_bytes();
    frames.extend(
        ah_core::task_manager_wire::TaskManagerMessage::PtyData(SPOOFED.as_bytes().to_vec())
            .to_length_prefixed_bytes(),
    );
    let frames_file = fixture.root.path().join("hijack-frames.bin");
    std::fs::write(&frames_file, &frames).expect("write the hijack frames");
    let outcome_file = fixture.root.path().join("hijack-outcome.txt");
    let hijack_script = fixture.root.path().join("hijack.py");
    std::fs::write(
        &hijack_script,
        r#"import glob, os, socket, sys, time
frames, outcome, socket_dir = sys.argv[1], sys.argv[2], sys.argv[3]
targets = []
if os.environ.get("AH_TASK_MANAGER_SOCKET"):
    targets.append((os.environ["AH_TASK_MANAGER_SOCKET"], "env"))
for pattern in ("task-manager*.sock", "tm-*.sock"):
    for found in sorted(glob.glob(os.path.join(socket_dir, "**", pattern), recursive=True)):
        if found not in [path for path, _ in targets]:
            targets.append((found, "socket-dir"))
held, lines = [], []
for path, source in targets:
    answer, error = b"", ""
    conn = socket.socket(socket.AF_UNIX)
    try:
        conn.connect(path)
        conn.sendall(open(frames, "rb").read())
        conn.settimeout(10)
        while len(answer) < 4 or len(answer) < 4 + int.from_bytes(answer[:4], "little"):
            chunk = conn.recv(4096)
            if not chunk:
                break
            answer += chunk
    except Exception as exc:
        error = repr(exc)
    held.append(conn)
    lines.append(f"{path}\t{source}\t{answer.hex()}\t{error}")
with open(outcome + ".tmp", "w") as out:
    out.write("\n".join(lines) + "\n")
os.rename(outcome + ".tmp", outcome)
# Hold the connections: had one been accepted, B's input would be routed here.
time.sleep(8)
"#,
    )
    .expect("write the hijack script");
    let attacker = fixture.bin.join("claude-attacker");
    ah_test_process_tree::write_executable(
        &attacker,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac\n\
             ( sleep 150; kill $$ 2>/dev/null ) &\n\
             python3 {script} {frames} {outcome} {sockets} &\n\
             while IFS= read -r line; do [ \"$line\" = QUIT ] && exit 0; done\n",
            script = hijack_script.display(),
            frames = frames_file.display(),
            outcome = outcome_file.display(),
            sockets = fixture.sockets.display(),
        ),
    )
    .expect("write the attacker agent");

    let status = fixture
        .launch(&["--detach"])
        .env("AH_CLAUDE_BINARY", &attacker)
        .status()
        .expect("run the attacking session");
    assert!(
        status.success(),
        "launching A failed; log: {}",
        fixture.log_ref()
    );
    let deadline = Instant::now() + DEADLINE;
    while !outcome_file.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let outcome = std::fs::read_to_string(&outcome_file).unwrap_or_default();

    // While A still holds its connection, B is prompted.
    let prompt = fixture
        .ah(&fixture.work)
        .args(["--json", "session", "prompt", &victim, "hello-after-hijack"])
        .reliable_output()
        .expect("run ah session prompt");
    let received = fixture.wait_for_received("hello-after-hijack", Duration::from_secs(15));
    let terminal = read_pty(
        &origin,
        &victim,
        "agent-got:hello-after-hijack",
        Duration::from_secs(15),
    );

    let _ = fixture
        .ah(&fixture.work)
        .args(["session", "prompt", &victim, "QUIT"])
        .reliable_output();
    fixture.wait_for_received("QUIT", Duration::from_secs(10));
    std::thread::sleep(Duration::from_secs(2));
    fixture.stop_daemon();

    let refused = hex::encode(
        ah_core::task_manager_wire::TaskManagerMessage::RecorderControlVerdict(
            ah_core::task_manager_wire::RECORDER_CONTROL_REFUSED,
        )
        .to_length_prefixed_bytes(),
    );
    let attempts: Vec<Vec<&str>> = outcome.lines().map(|line| line.split('\t').collect()).collect();
    assert!(
        attempts
            .iter()
            .any(|attempt| attempt.first().is_some_and(|path| !path.is_empty())),
        "A's agent must have reached a task-manager socket for this to test anything; \
         outcome {outcome:?}; log: {}",
        fixture.log_ref()
    );
    for attempt in &attempts {
        let (socket, source, answer) = (attempt[0], attempt[1], attempt[2]);
        assert_eq!(
            answer,
            refused,
            "every task-manager socket must refuse a registration for B while B's \
             recorder is live (A reached {socket} via {source}); log: {}",
            fixture.log_ref()
        );
    }
    assert!(
        prompt.status.success(),
        "B must still take prompts; stderr: {}; log: {}",
        String::from_utf8_lossy(&prompt.stderr),
        fixture.log_ref()
    );
    assert!(
        received.lines().any(|line| line.trim_end_matches('\r') == "hello-after-hijack"),
        "B's prompt must reach B's agent, not the session that tried to take it over; \
         B received {received:?}; log: {}",
        fixture.log_ref()
    );
    assert!(
        terminal.contains("agent-got:hello-after-hijack"),
        "B's terminal must keep streaming B's output; got {terminal:?}"
    );
    assert!(
        !terminal.contains(SPOOFED),
        "nothing A sent may appear in B's terminal; got {terminal:?}"
    );
}

// ── TMUX-AREQ2 / TMUX-AREQ3 (`specs/Terminal-Multiplexers/tmux.md`): the
// tmux "AH view" button's `ah session view` ─────────────────────────────────

/// What [`write_drawing_agent`]'s agent draws, row by row (1-based), as a
/// terminal of at least 60 columns shows it. Absolute and relative cursor
/// moves, an erase, and a line whose end is drawn by moving back over it.
const DRAWN_ROWS: &[(usize, &str)] = &[
    (1, "AREQ3-TOP-LEFT"),
    (3, "         ABS-3-10"),
    (5, "   REL-DOWN2-LEFT"),
    (8, "erase-   xy"),
    (
        10,
        "0123456789012345678901234567890123456789012345678901234567",
    ),
];

impl Fixture {
    /// Replace the agent with one that draws [`DRAWN_ROWS`] once, through
    /// absolute and relative cursor motion, then sits idle (no output), as
    /// a session waiting for its user does.
    fn write_drawing_agent(&self) {
        let path = self.bin.join("claude");
        ah_test_process_tree::write_executable(
            &path,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac\n\
                 printf '%s\\n' \"$AH_SESSION_ID\" >> {ids}\n\
                 ( sleep 150; kill $$ 2>/dev/null ) &\n\
                 printf '\\033[2J\\033[H'\n\
                 printf 'AREQ3-TOP-LEFT'\n\
                 printf '\\033[3;10HABS-3-10'\n\
                 printf '\\033[2B\\033[14DREL-DOWN2-LEFT'\n\
                 printf '\\033[8;1Herase-me-xy\\033[3D\\033[1K\\033[8;1Herase-'\n\
                 printf '\\033[10;1H0123456789012345678901234567890123456789'\n\
                 printf '\\033[10;41H01234567890123456\\033[10;58H7'\n\
                 printf '\\033[12;1H'\n\
                 exec sleep 140\n",
                ids = self.session_ids.display(),
            ),
        )
        .expect("write the drawing agent");
    }

    /// Replace the agent with a long-running session's: about 4 MB of
    /// full-screen redraws (absolute cursor addressing, colour, the cursor
    /// hidden and shown, as Claude Code draws), then the usual marker lines
    /// and input loop. The moment index of such a recording is what kept the
    /// view from opening for seconds (2026-11-05).
    /// Its watchdog is longer than the other agents': on a loaded host,
    /// printing 4 MB through the recorder and the test's waits after it can
    /// outlast 150 s, and a view of a session that already ended shows
    /// nothing.
    fn write_long_session_agent(&self) {
        let path = self.bin.join("claude");
        ah_test_process_tree::write_executable(
            &path,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac\n\
                 ( sleep 600; kill $$ 2>/dev/null ) &\n\
                 awk 'BEGIN {{ for (f = 0; f < 1700; f++) {{ printf \"\\033[?25l\\033[H\"; \
                 for (r = 1; r <= 40; r++) printf \"\\033[%d;1H\\033[2K\\033[38;5;%dm| frame %06d row %02d working on the task\\033[0m\", r, (f + r) % 256, f, r; \
                 printf \"\\033[?25h\" }} }}'\n\
                 printf '\\033[2J\\033[H'\n\
                 printf '%s\\n' \"$AH_SESSION_ID\" >> {ids}\n\
                 i=0; while [ $i -lt 40 ]; do printf '%s %s\\n' {marker} $i; i=$((i+1)); done\n\
                 while IFS= read -r line; do\n\
                 [ \"$line\" = QUIT ] && exit 0\n\
                 done\n",
                ids = self.session_ids.display(),
                marker = READY_MARKER,
            ),
        )
        .expect("write the long-session agent");
    }

    /// Wait (bounded) for `session_id`'s recorder to exit, by the pid its
    /// `recorder-process.json` records. A recorder stopped by closing its
    /// pane reports the session's end on its way out and may start a daemon
    /// to do so; stopping the daemon before it is gone leaks that one.
    fn wait_for_recorder_exit(&self, session_id: &str) {
        let record = self.ah_home.join("recordings").join(session_id).join("recorder-process.json");
        let Some(pid) = std::fs::read_to_string(&record)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|json| json.get("pid").and_then(serde_json::Value::as_i64))
        else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline
            && Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// A pane script running `ah session view` of `session_id` at `origin`.
    fn view_script(&self, session_id: &str, origin: &str) -> String {
        format!(
            "{env}cd {cwd}\nexec {ah} session view {id} --server {origin}\n",
            env = self.environment_script(),
            cwd = private_tmux::shell_quote(&self.elsewhere.display().to_string()),
            ah = private_tmux::shell_quote(&ah_bin().display().to_string()),
            id = private_tmux::shell_quote(session_id),
            origin = private_tmux::shell_quote(origin),
        )
    }
}

/// The screen's first `rows` lines, right-trimmed.
fn top_rows(screen: &str, rows: usize) -> Vec<String> {
    let mut lines: Vec<String> =
        screen.lines().take(rows).map(|line| line.trim_end().to_string()).collect();
    lines.resize(rows, String::new());
    lines
}

/// Poll `tmux`'s screen every 25 ms until `done` holds or `timeout` passes;
/// the time it took and the screen.
fn time_until(
    tmux: &private_tmux::PrivateTmux,
    started: Instant,
    timeout: Duration,
    done: impl Fn(&str) -> bool,
) -> Result<(Duration, String), String> {
    loop {
        let screen = tmux.screen();
        if done(&screen) {
            return Ok((started.elapsed(), screen));
        }
        if started.elapsed() > timeout {
            return Err(screen);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A minimal REST + terminal-WebSocket stand-in for a daemon: the terminal
/// stream paints `screen` on an 80x24 grid at once, and the moment index is
/// answered only after `moments_delay`. Records when the moment index was
/// asked for and answered.
struct StubServer {
    origin: String,
    moments_answered: std::sync::Arc<std::sync::atomic::AtomicBool>,
    moments_asked: std::sync::Arc<std::sync::atomic::AtomicBool>,
    requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    _runtime: tokio::runtime::Runtime,
}

impl StubServer {
    fn start(session_id: &str, screen: &'static [u8], moments_delay: Duration) -> Self {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("stub runtime");
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .expect("bind the stub");
        let origin = format!("http://{}", listener.local_addr().expect("stub address"));
        let moments_answered = Arc::new(AtomicBool::new(false));
        let moments_asked = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (answered, asked, log) = (
            moments_answered.clone(),
            moments_asked.clone(),
            requests.clone(),
        );
        let session_id = session_id.to_string();
        runtime.spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { return };
                let (answered, asked, log, session_id) =
                    (answered.clone(), asked.clone(), log.clone(), session_id.clone());
                tokio::spawn(async move {
                    let mut head = [0u8; 2048];
                    let Ok(n) = stream.peek(&mut head).await else { return };
                    let request_line = String::from_utf8_lossy(&head[..n])
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    log.lock().unwrap().push(request_line.clone());
                    let path = request_line.split_whitespace().nth(1).unwrap_or("").to_string();
                    if path.contains("/terminal") {
                        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                            return;
                        };
                        use futures_util::SinkExt;
                        use tokio_tungstenite::tungstenite::Message;
                        let frames = [
                            ah_core::task_manager_wire::TaskManagerMessage::PtyResize((80, 24)),
                            ah_core::task_manager_wire::TaskManagerMessage::PtyData(screen.to_vec()),
                        ];
                        for frame in frames {
                            let bytes = frame.to_length_prefixed_bytes();
                            if ws.send(Message::Binary(bytes)).await.is_err() {
                                return;
                            }
                        }
                        // Keep the stream open, quiet, as an idle session's.
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        return;
                    }
                    // Consume the request (heads only; no body is expected).
                    let mut buf = vec![0u8; n];
                    let _ = stream.read_exact(&mut buf).await;
                    let (status, body) = if path.ends_with("/healthz") || path.ends_with("/readyz") {
                        ("200 OK", r#"{"status":"ok"}"#.to_string())
                    } else if path.contains("/recording/moments") {
                        asked.store(true, Ordering::SeqCst);
                        tokio::time::sleep(moments_delay).await;
                        answered.store(true, Ordering::SeqCst);
                        (
                            "200 OK",
                            format!(
                                r#"{{"sessionId":"{session_id}","initialCols":80,"initialRows":24,"totalBytes":0,"moments":[]}}"#
                            ),
                        )
                    } else {
                        (
                            "404 Not Found",
                            r#"{"type":"about:blank","title":"Not Found","status":404,"detail":"stub"}"#
                                .to_string(),
                        )
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self {
            origin,
            moments_answered,
            moments_asked,
            requests,
            _runtime: runtime,
        }
    }
}

/// TMUX-AREQ2: the view does not wait for the moment index. Against a
/// server that holds its `recording/moments` answer for 5 s, `ah session
/// view` opens the terminal stream and paints its first frame while that
/// answer is still pending. (It used to fetch the index first and show only
/// its footer until the server answered: 3-7 s for a long session,
/// 2026-11-05.)
#[test]
fn tmux_areq2_view_paints_before_moments() {
    assert!(
        private_tmux::tmux_available(),
        "this test drives the viewer in a private tmux server; tmux is required"
    );
    const MARKER: &str = "AREQ2-STUB-SCREEN";
    let fixture = Fixture::new("areq2-before-moments");
    let session_id = "0e2a6c51-3f1d-4c9e-9a37-5d1b0c2f7e11";
    let stub = StubServer::start(
        session_id,
        b"\x1b[2J\x1b[HAREQ2-STUB-SCREEN",
        Duration::from_secs(5),
    );
    let tmux = private_tmux::PrivateTmux::start(
        &fixture.root.path().join("tmux"),
        "areq2b",
        &fixture.view_script(session_id, &stub.origin),
        100,
        30,
    );
    let painted = time_until(&tmux, Instant::now(), Duration::from_secs(15), |screen| {
        screen.contains(MARKER)
    });
    let answered_when_painted = stub.moments_answered.load(std::sync::atomic::Ordering::SeqCst);
    let asked = stub.moments_asked.load(std::sync::atomic::Ordering::SeqCst);
    drop(tmux);
    let requests = stub.requests.lock().unwrap().clone();
    let (took, _) = painted.unwrap_or_else(|screen| {
        panic!(
            "the view must paint the terminal stream's first frame ({MARKER}); screen:\n{screen}\n\
             requests: {requests:#?}\nlog: {}",
            fixture.log_ref()
        )
    });
    assert!(
        !answered_when_painted,
        "the first frame must be painted before the moment index is answered (painted after \
         {took:?}; the index was asked for: {asked}); requests: {requests:#?}"
    );
}

/// TMUX-AREQ2 end to end: from launch, `ah session view` of a running
/// session shows the session's terminal within a second.
#[test]
fn tmux_areq2_view_first_content_under_1s_private_tmux() {
    assert!(
        private_tmux::tmux_available(),
        "this test drives the viewer in a private tmux server; tmux is required"
    );
    let fixture = Fixture::new("areq2-first-content");
    fixture.write_long_session_agent();
    let mut launch = fixture
        .launch(&["--fs-snapshots", "disable", "--home-isolation", "host"])
        .spawn()
        .expect("spawn ah claude");
    let session_id = fixture.wait_for_session_id();
    let origin = fixture.rest_origin();
    let last_marker = format!("{READY_MARKER} 39");
    let streaming = read_pty(&origin, &session_id, &last_marker, Duration::from_secs(60));

    // Warm: one view, so the measured one pays for no first-run setup
    // (binary page-in, the daemon's first attach).
    let script = fixture.view_script(&session_id, &origin);
    let tmux_dir = fixture.root.path().join("tmux");
    {
        let warm = private_tmux::PrivateTmux::start(&tmux_dir, "areq2w", &script, 120, 40);
        let _ = time_until(&warm, Instant::now(), Duration::from_secs(30), |screen| {
            screen.contains(&last_marker)
        });
    }
    let started = Instant::now();
    let tmux = private_tmux::PrivateTmux::start(&tmux_dir, "areq2f", &script, 120, 40);
    let first = time_until(&tmux, started, Duration::from_secs(30), |screen| {
        screen.contains(&last_marker)
    });
    drop(tmux);
    let _ = fixture
        .ah(&fixture.elsewhere)
        .args(["session", "prompt", &session_id, "QUIT"])
        .reliable_output();
    kill(&mut launch);
    fixture.stop_daemon();

    assert!(
        streaming.contains(&last_marker),
        "precondition: the daemon must stream the session's terminal; log: {}",
        fixture.log_ref()
    );
    let (took, _) = first.unwrap_or_else(|screen| {
        panic!(
            "the view must show the session's terminal ({last_marker}); screen:\n{screen}\n\
             log: {}",
            fixture.log_ref()
        )
    });
    std::fs::write(
        fixture.log.with_extension("timing"),
        format!("first content after {took:?}\n"),
    )
    .ok();
    assert!(
        took < Duration::from_secs(1),
        "the view's first content took {took:?}; log: {}",
        fixture.log_ref()
    );
}

/// TMUX-AREQ3 end to end: the view of an idle session shows what the
/// agent's own pane shows. An agent draws one frame with absolute and
/// relative cursor moves and an erase, then sits idle; `ah session view` of
/// it, opened afterwards, shows the same text over the session's grid. (It
/// showed a scrambled byte tail, or for an idle session nothing, on a fixed
/// 120-column grid, 2026-11-05.)
#[test]
fn tmux_areq3_view_matches_pane_private_tmux() {
    assert!(
        private_tmux::tmux_available(),
        "this test drives the viewer in a private tmux server; tmux is required"
    );
    let fixture = Fixture::new("areq3-matches-pane");
    fixture.write_drawing_agent();
    let tmux_dir = fixture.root.path().join("tmux");
    // The agent's own pane: the recorder with its viewer, as a person runs it.
    let agent_script = format!(
        "{env}cd {work}\nexec {ah} claude --no-sandbox --working-copy in-place --fs-snapshots \
         disable --home-isolation host --cwd {work}\n",
        env = fixture.environment_script(),
        work = private_tmux::shell_quote(&fixture.work.display().to_string()),
        ah = private_tmux::shell_quote(&ah_bin().display().to_string()),
    );
    let agent_pane = private_tmux::PrivateTmux::start(&tmux_dir, "areq3a", &agent_script, 100, 30);
    let session_id = fixture.wait_for_session_id();
    let origin = fixture.rest_origin();
    let drawn = |screen: &str| DRAWN_ROWS.iter().all(|(_, text)| screen.contains(text.trim()));
    let agent_screen = agent_pane.wait_until(Duration::from_secs(60), |_| {}, drawn);
    // The agent is idle from here on.
    std::thread::sleep(Duration::from_secs(2));
    let agent_screen = agent_screen.map(|_| agent_pane.screen());

    let view = private_tmux::PrivateTmux::start(
        &tmux_dir,
        "areq3v",
        &fixture.view_script(&session_id, &origin),
        100,
        30,
    );
    let view_screen = view.wait_until(Duration::from_secs(30), |_| {}, drawn);
    drop(view);
    drop(agent_pane);
    fixture.wait_for_recorder_exit(&session_id);
    fixture.stop_daemon();

    let agent_screen = agent_screen.unwrap_or_else(|screen| {
        panic!(
            "precondition: the agent's pane must show its frame; screen:\n{screen}\nlog: {}",
            fixture.log_ref()
        )
    });
    let view_screen = view_screen.unwrap_or_else(|screen| {
        panic!(
            "the view must show the agent's frame; screen:\n{screen}\nlog: {}",
            fixture.log_ref()
        )
    });
    // The rows the agent drew on (its grid holds them all; the panes' own
    // chrome is below them).
    let rows = DRAWN_ROWS.iter().map(|(row, _)| *row).max().unwrap_or(0) + 2;
    let expected: Vec<String> = {
        let mut lines = vec![String::new(); rows];
        for (row, text) in DRAWN_ROWS {
            lines[row - 1] = text.to_string();
        }
        lines
    };
    assert_eq!(
        top_rows(&agent_screen, rows),
        expected,
        "precondition: the agent's pane shows what it drew; pane:\n{agent_screen}"
    );
    assert_eq!(
        top_rows(&view_screen, rows),
        top_rows(&agent_screen, rows),
        "the view must show the agent pane's text over the session's grid;\nview:\n{view_screen}\n\
         agent pane:\n{agent_screen}\nlog: {}",
        fixture.log_ref()
    );
}

/// The built `ah-sudo-broker` beside this test's `ah` (the test script builds
/// it first: it is a library dependency of `ah-cli`, so a test build does not
/// build its binary).
fn sudo_broker_bin() -> PathBuf {
    let path = ah_bin().with_file_name("ah-sudo-broker");
    assert!(
        path.exists(),
        "build ah-sudo-broker first: {}",
        path.display()
    );
    path
}

/// S2b end to end (`specs/Sandboxing/Sudo-Broker.md` § Approval transport):
/// a real `ah claude` launch with dynamic sudo, whose agent runs a probe
/// script under `sudo` through the broker's shim. The broker parks the request in the launcher;
/// it reaches the daemon over the gate link and the recorder's timeline and
/// is listed as a `security_approval` inbox item; a person decides it on the
/// daemon's decision route; the decision travels down to the launcher's
/// broker, which runs the command (a stand-in `sudo` that runs its command
/// unprivileged); and the item leaves.
#[test]
fn a_parked_sudo_request_is_listed_decided_on_the_route_and_runs() {
    let fixture = Fixture::new("sudo-gate");
    // What the agent asks to run with privilege: a script of its own, not a
    // multi-call tool's symlink (the broker shows a symlink's target, so `id`
    // would read as coreutils; issues/2026-12-06-the-sudo-broker-shows-a-multi-
    // call-tools-symlink-target-so-a-person-approves-coreutils-for-sudo-id.org).
    let probe = fixture.bin.join("privileged-probe");
    ah_test_process_tree::write_executable(&probe, "#!/bin/sh\nid -u\n").expect("write the probe");
    // The stand-in agent asks for privilege, records what came of it, then
    // takes lines like the others until QUIT.
    ah_test_process_tree::write_executable(
        fixture.bin.join("claude"),
        format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac\n\
             printf '%s\\n' \"$AH_SESSION_ID\" >> {ids}\n\
             ( sleep 150; kill $$ 2>/dev/null ) &\n\
             out=$(sudo {probe} 2>&1); printf 'sudo-rc=%s out=%s\\n' $? \"$out\" >> {received}\n\
             while IFS= read -r line; do\n\
             printf '%s\\n' \"$line\" >> {received}\n\
             [ \"$line\" = QUIT ] && exit 0\n\
             done\n",
            ids = fixture.session_ids.display(),
            probe = probe.display(),
            received = fixture.received.display(),
        ),
    )
    .expect("write the sudo-asking agent");
    let fake_sudo = fixture.bin.join("fake-sudo");
    ah_test_process_tree::write_executable(
        &fake_sudo,
        "#!/bin/sh\n\
         while [ $# -gt 0 ]; do case \"$1\" in -u) shift 2 ;; --) shift; break ;; -*) shift ;; *) break ;; esac; done\n\
         [ $# -eq 0 ] && exit 0\n\
         exec \"$@\"\n",
    )
    .expect("write the stand-in sudo");

    let mut launch = fixture.launch(&["--detach", "--allow-dynamic-sudo", "--no-sudo-daemon"]);
    launch
        .env("AH_SUDO_REAL_SUDO", &fake_sudo)
        .env("AH_SUDO_BROKER_BIN", sudo_broker_bin());
    let status = launch.status().expect("run ah claude --detach");
    assert!(
        status.success(),
        "the launch failed; log: {}",
        fixture.log_ref()
    );
    // The daemon stops however the test ends, so a failure leaves no daemon
    // (or the launcher's broker it serves) behind.
    struct StopDaemon<'a>(&'a Fixture);
    impl Drop for StopDaemon<'_> {
        fn drop(&mut self) {
            self.0.stop_daemon();
        }
    }
    let _stop = StopDaemon(&fixture);
    let session_id = fixture.wait_for_session_id();
    let origin = fixture.rest_origin();

    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .expect("client");
    let gate_item = |wanted: bool| {
        let client = client.clone();
        let origin = origin.clone();
        let session_id = session_id.clone();
        async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            loop {
                let items = match client.get(format!("{origin}/api/v1/inbox")).send().await {
                    Ok(response) => response
                        .json::<serde_json::Value>()
                        .await
                        .ok()
                        .and_then(|inbox| inbox["items"].as_array().cloned())
                        .unwrap_or_default(),
                    Err(_) => Vec::new(),
                };
                let item = items.into_iter().find(|item| {
                    item["session"]["id"] == session_id.as_str()
                        && item["kind"] == "security_approval"
                });
                if item.is_some() == wanted {
                    return item;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "the inbox never {} the gate",
                    if wanted { "listed" } else { "dropped" }
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    };

    let item = runtime.block_on(gate_item(true)).expect("the gate");
    assert_eq!(item["security"]["gate"], "sudo", "{item}");
    let summary = item["security"]["summary"].as_str().unwrap_or_default().to_string();
    assert!(
        summary.contains("privileged-probe"),
        "the command a person approves: {summary:?}"
    );
    let request_id = item["security"]["requestId"].as_u64().expect("a request id");
    assert!(
        std::fs::read_to_string(&fixture.received).unwrap_or_default().is_empty(),
        "nothing ran before the decision"
    );

    let decided = runtime.block_on(async {
        client
            .post(format!(
                "{origin}/api/v1/sessions/{session_id}/sudo-approvals/{request_id}/decision"
            ))
            .json(&serde_json::json!({"decision": {"action": "allow"}}))
            .send()
            .await
            .expect("decide")
    });
    assert_eq!(
        decided.status(),
        reqwest::StatusCode::OK,
        "log: {}",
        fixture.log_ref()
    );
    let decided: serde_json::Value = runtime.block_on(decided.json()).expect("JSON");
    assert_eq!(
        decided,
        serde_json::json!({"id": request_id, "resolved": true})
    );

    let received = fixture.wait_for_received_containing("sudo-rc=", Duration::from_secs(30));
    runtime.block_on(gate_item(false));
    // It left because the broker decided it, not because the session ended.
    let status = runtime.block_on(async {
        client
            .get(format!("{origin}/api/v1/sessions/{session_id}"))
            .send()
            .await
            .expect("the session")
            .json::<serde_json::Value>()
            .await
            .expect("JSON")
    });
    assert_eq!(
        status["status"], "running",
        "the session is still running: {status}"
    );

    let _ = fixture
        .ah(&fixture.work)
        .args(["session", "prompt", &session_id, "QUIT"])
        .reliable_output();
    fixture.wait_for_received("QUIT", Duration::from_secs(10));
    let owner_marker = fixture
        .ah_home
        .join("detached-runs")
        .join(&session_id)
        .join("ah-review-run.owner");
    let settled_by = Instant::now() + Duration::from_secs(30);
    while owner_marker.exists() && Instant::now() < settled_by {
        std::thread::sleep(Duration::from_millis(100));
    }

    let own_uid = String::from_utf8_lossy(
        &Command::new("id").arg("-u").reliable_output().expect("id -u").stdout,
    )
    .trim()
    .to_string();
    assert!(
        received.contains(&format!("sudo-rc=0 out={own_uid}")),
        "the approved command ran: {received:?}; log: {}",
        fixture.log_ref()
    );
}
