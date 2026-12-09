// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! Keys typed into the terminal of an `ah <agent> --no-sandbox --working-copy
//! in-place --fs-snapshots disable --home-isolation host` launch reach the
//! agent: the composition the fleet's `ai --ah-lite --no-tmux <agent>` runs
//! (FC4 UXFIX, HL15, HL7 and HL22 of
//! `milestones/2026-10-16-Host-Home-Launch-Composition.milestones.org`).
//! Esc is the agent's on every press while the agent runs; the recorder
//! closes on the leader followed by `keys:close-session-to-dashboard`
//! (`Ctrl+6 F10`) instead (`specs/ah-agent-record.md` § "Keys in the live
//! recorder" and §6.0.5).
//!
//! The launch runs in a real pseudo-terminal: a pane of a private tmux server
//! (`tmux -L <unique> -f /dev/null` under its own `TMUX_TMPDIR`, killed when
//! the test ends, whatever the outcome), and keys are typed with
//! `tmux send-keys` / `paste-buffer -p` exactly as a terminal delivers them.
//! The recorder's live viewer reads them from that terminal and writes them to
//! the agent's PTY.
//!
//! * `recorder_delivers_keys_to_the_agent_pty`: a stand-in agent (a shell
//!   script in raw mode that logs every byte it reads, and enables bracketed
//!   paste) receives Esc as the session's first key and a second Esc right
//!   after it (neither ends the session nor shows a prompt of the
//!   recorder's), Enter and C-m as CR, Down, Alt+x, Ctrl-C and a bracketed
//!   multi-line paste; leader F10 ends the session and neither key is
//!   written to the agent.
//! * `recorder_forwards_a_typed_burst_in_one_write`: a note typed in one
//!   burst (`send-keys -l`) reaches the agent in one write, and the Enter
//!   pressed 0.3 s later in a read of its own (§4.1 "Input keeps the pieces
//!   the terminal sent").
//! * `recorder_live_view_switches_to_agent_activity_and_back`: the live
//!   viewer's status row names the leader and shows neither a switch
//!   affordance nor, in this `--fs-snapshots disable` launch, a changes
//!   segment (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1, SVSB-AREQ4);
//!   leader F4 flips to the Agent Activity view ("F4 Switch to Claude TUI")
//!   and back to the agent's terminal, which kept everything the agent
//!   printed meanwhile (`specs/ah-agent-record.md` §6.0.2, §6.0.5).
//! * `recorder_question_mark_mid_prompt_reaches_the_agent`,
//!   `recorder_leader_palette_switches_views_and_bare_f4_is_the_agents`,
//!   `recorder_forwards_wheel_to_a_mouse_tracking_agent` and
//!   `recorder_leaves_wheel_to_tmux_when_the_agent_tracks_no_mouse`: the
//!   leader key, the command palette and the mouse (§6.0.5 LRK-AREQ1..8).
//!   The mouse tests attach a tmux client from a pseudo-terminal of their
//!   own and type an SGR wheel event into it, which tmux handles as a real
//!   one (`mouse on`).
//! * `recorder_gives_the_agent_the_whole_pane`: the agent's terminal gets
//!   every column of the pane and every row but the status bar's, at the
//!   start and after a resize, and nothing is drawn beside its output.
//! * `headless_mirror_leaves_no_alternate_screen_banner_in_the_pane`: with
//!   `--no-viewer` the recorder mirrors the agent's output to the pane, and
//!   a stand-in's leave from the alternate screen redraws the main screen
//!   there (HL19), so its sign-in interstitial is not left on the pane.
//! * `capture_wrapper_logs_and_panics_reach_the_log_file_not_the_agents_terminal`:
//!   the capture wrapper, which shares the agent's terminal, logs to a file at
//!   its own filter; notification clients that disconnect and a panic of the
//!   wrapper leave nothing on the pane, the disconnect is a `DEBUG` record and
//!   the panic is in the log (`specs/LLM-Request-Capture.md` § "The wrapper's own
//!   log").
//! * `recorder_mirrors_the_agents_cursor`: the pane's cursor is the agent's
//!   (position, visibility, shape), the command palette owns it while open,
//!   and text after a wide character stays in the agent's columns
//!   (`specs/ah-agent-record.md` §6.0.6).
//! * `ssh_from_a_recorded_session_is_intact`: a stand-in agent's `ssh`
//!   (the command-trace shim preloaded, its recorder live) downloads 2 MB
//!   intact from a private `sshd`, and an interactive `ssh -tt` answers typed
//!   input and exits 0 (`specs/Command-Execution-Tracing.md` § "2. Fail-Open
//!   Connection Strategy").
//! * `real_claude_tui_accepts_keys_through_the_recorder` and
//!   `real_codex_tui_accepts_keys_through_the_recorder`: the real Claude Code
//!   and Codex TUIs. Each key's effect must show on the agent's screen: the
//!   folder-trust dialog moves with the arrows and is confirmed with Enter;
//!   Esc cancels the model picker; a bracketed paste lands as one multi-line
//!   input; Ctrl-C clears it.
//! * `real_claude_placeholder_launch_asks_no_api_key_question`: a launch that
//!   hands Claude Code a placeholder credential (a custom `--llm-api`
//!   endpoint without a key, the same carrier as remote LLM proxy mode's
//!   `ah-proxy-managed`) starts without "Do you want to use this API key?",
//!   with the caller's HOME and with an isolated one.
//! * `real_codex_first_esc_closes_the_hooks_review`: the operator's report
//!   (HL22): Codex's startup "Hooks need review" screen, for a hook the
//!   scratch HOME's `config.toml` declares and never trusted, closes on the
//!   first Esc, pressed once.
//! * `real_claude_esc_interrupts_a_turn_and_double_esc_is_claudes`: the first
//!   Esc interrupts a running Claude Code turn; Claude Code's own double Esc
//!   (clear the input) reaches it and the session stays; F10 closes it.
//!
//! The real-TUI tests need the binaries (`AH_CLAUDE_BINARY` /
//! `AH_CODEX_BINARY`, else `claude` / `codex` on `PATH`) and skip with a
//! message naming the missing one. They never log in: HOME (and
//! `_AH_TEST_HOME`, `AH_HOME`, `XDG_RUNTIME_DIR` and the XDG base
//! directories) are temporary directories with no real credential; Claude
//! Code gets an onboarding-complete `.claude.json` and no login, Codex a dummy API key in its `auth.json`. No
//! prompt is submitted except in the turn-interrupt test, whose endpoint is a
//! local listener; the placeholder test's endpoint is one too.
//!
//! Stand-ins, and why: the byte-logging agent observes the exact bytes the
//! recorder writes, which no real TUI exposes. The turn-interrupt test's
//! `--llm-api` endpoint accepts connections and never answers: Esc can only
//! interrupt a turn that is in flight, and a real provider would need a
//! credential and could finish the turn first. Claude Code itself, the
//! recorder and the terminal are real. Every test needs `tmux` and skips
//! without it.

use ah_process_output::ReliableOutput;
use std::{
    io::Write as _,
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

#[path = "common/private_tmux.rs"]
mod private_tmux;

// The private OpenSSH server the command-trace shim tests use.
#[path = "../../ah-command-trace-e2e-tests/tests/support/private_sshd.rs"]
mod private_sshd;

use private_tmux::{PrivateTmux, server_command, tmux_available};

/// How long a screen may take to appear. A debug `ah <agent>` launch starts its
/// daemon first, which took over a minute on a heavily loaded host.
const SCREEN_TIMEOUT: Duration = Duration::from_secs(150);
/// Longer than the recorder's double-ESC confirmation window (1 s), so an
/// Esc typed after another one is a single press again.
const AFTER_ESC: Duration = Duration::from_millis(1600);

struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_cli_test_logs");
        std::fs::create_dir_all(&dir).expect("create log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { file, path }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

/// The shared private tmux server (`common/private_tmux.rs`: its own socket
/// and `TMUX_TMPDIR`, no configuration, killed on drop or when the test
/// process dies), with the pasting and logged waits these tests use.
struct TmuxServer(PrivateTmux);

impl std::ops::Deref for TmuxServer {
    type Target = PrivateTmux;

    fn deref(&self) -> &PrivateTmux {
        &self.0
    }
}

impl TmuxServer {
    fn start(root: &Path, label: &str, shell_command: &str) -> Self {
        Self(PrivateTmux::start_running(
            &root.join("tmux"),
            label,
            &[shell_command],
            140,
            40,
        ))
    }

    /// Paste `text` as a terminal does: bracketed when the application in the
    /// pane asked for it (the recorder always does).
    fn paste(&self, text: &str) {
        let mut load = self
            .command()
            .args(["load-buffer", "-b", "ahux", "-"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("tmux load-buffer");
        load.stdin
            .take()
            .expect("stdin")
            .write_all(text.as_bytes())
            .expect("buffer text");
        assert!(load.wait().expect("load-buffer").success());
        let status = self
            .command()
            .args(["paste-buffer", "-p", "-d", "-b", "ahux", "-t", "t"])
            .status()
            .expect("tmux paste-buffer");
        assert!(status.success(), "tmux paste-buffer");
    }

    /// Wait until `done` holds for the screen; panics with the screen and
    /// `what` otherwise.
    fn wait_for(&self, log: &mut TestLog, what: &str, done: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + SCREEN_TIMEOUT;
        loop {
            let screen = self.screen();
            if done(&screen) {
                log.line(format!("== {what}: ok\n{screen}"));
                return screen;
            }
            if Instant::now() > deadline {
                log.line(format!("== {what}: TIMEOUT\n{screen}"));
                panic!(
                    "timed out waiting for {what}; screen:\n{screen}\nlog: {}",
                    log.path.display()
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

impl TmuxServer {
    /// Press `key` until `done` holds for the screen. A TUI that has just
    /// drawn a screen may not be reading keys yet, so the first press waits
    /// for it to settle and a press that changed nothing is repeated (at
    /// most three times). Panics with the screen otherwise.
    fn press_until(
        &self,
        log: &mut TestLog,
        what: &str,
        key: &str,
        done: impl Fn(&str) -> bool,
    ) -> String {
        self.press_keys_until(log, what, &[key], done)
    }

    /// [`Self::press_until`] for a key sequence typed as one press (the
    /// leader and its follower, `["C-^", "F4"]`).
    fn press_keys_until(
        &self,
        log: &mut TestLog,
        what: &str,
        keys: &[&str],
        done: impl Fn(&str) -> bool,
    ) -> String {
        let key = keys.join(" ");
        std::thread::sleep(Duration::from_millis(800));
        for attempt in 1..=3 {
            self.keys(keys);
            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline {
                let screen = self.screen();
                if done(&screen) {
                    log.line(format!("== {what}: ok after {attempt} press(es)\n{screen}"));
                    return screen;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            log.line(format!("== {what}: press {attempt} changed nothing yet"));
        }
        let screen = self.screen();
        log.line(format!("== {what}: FAILED\n{screen}"));
        panic!(
            "{what}: no effect of {key}; screen:\n{screen}\nlog: {}",
            log.path.display()
        );
    }
}

/// The agent binary under test: `binary_env`, else `name` on `PATH`.
fn agent_binary(binary_env: &str, name: &str) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(binary_env).filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(path));
    }
    which::which(name).ok()
}

/// A temporary world for one launch: HOME, AH_HOME, a git working copy and a
/// short runtime directory (sockets live there).
struct World {
    root: tempfile::TempDir,
    runtime: tempfile::TempDir,
}

impl World {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("temp root");
        for dir in ["home", "ah-home", "work"] {
            std::fs::create_dir_all(root.path().join(dir)).expect("mkdir");
        }
        let work = root.path().join("work");
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        ] {
            let status = Command::new("git").args(args).current_dir(&work).status().expect("git");
            assert!(status.success(), "git {args:?}");
        }
        let runtime =
            tempfile::Builder::new().prefix("ahux").tempdir_in("/tmp").expect("runtime dir");
        Self { root, runtime }
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn work(&self) -> PathBuf {
        self.root.path().join("work")
    }

    /// A script that runs `ah <launcher> <the --ah-lite composition> [extra]
    /// -- <agent_args>` with the isolated environment, then reports its exit
    /// status on the screen and keeps the pane open.
    fn launch_script(
        &self,
        launcher: &str,
        extra_args: &[&str],
        agent_args: &[&str],
        env: &[(&str, String)],
    ) -> String {
        let quote = |value: &str| format!("'{}'", value.replace('\'', r"'\''"));
        let mut vars: Vec<(String, String)> = vec![
            ("HOME".into(), self.home().display().to_string()),
            ("_AH_TEST_HOME".into(), self.home().display().to_string()),
            (
                "AH_HOME".into(),
                self.root.path().join("ah-home").display().to_string(),
            ),
            (
                "XDG_RUNTIME_DIR".into(),
                self.runtime.path().display().to_string(),
            ),
            ("TERM".into(), "xterm-256color".into()),
        ];
        // The XDG base directories inside the scratch HOME: the runner's own
        // values would otherwise point the launch's configuration, data (its
        // log, on Linux) and caches at the developer's home whatever HOME
        // says. A test's own `env` is exported after these and overrides them.
        for (key, dir) in [
            ("XDG_CONFIG_HOME", ".config"),
            ("XDG_DATA_HOME", ".local/share"),
            ("XDG_STATE_HOME", ".local/state"),
            ("XDG_CACHE_HOME", ".cache"),
        ] {
            vars.push((key.into(), self.home().join(dir).display().to_string()));
        }
        if let Some(proxy) = ah_test_paths::find_executable("llm-api-proxy") {
            vars.push(("AH_LLM_API_PROXY_BIN".into(), proxy.display().to_string()));
        }
        if let Some(shim) = command_trace_shim() {
            vars.push(("AH_CMDTRACE_SHIM_PATH".into(), shim.display().to_string()));
        }
        vars.extend(env.iter().map(|(key, value)| ((*key).to_string(), value.clone())));
        let mut script = String::from("#!/usr/bin/env bash\n");
        script.push_str(&format!(
            "cd {}\n",
            quote(&self.work().display().to_string())
        ));
        // Nothing of the caller's agent session or credentials leaks in.
        script.push_str(
            "unset TMUX TMUX_PANE ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN ANTHROPIC_BASE_URL \
             CLAUDE_CODE_OAUTH_TOKEN AH_CLAUDE_CREDENTIALS_JSON_FILE OPENAI_API_KEY \
             CODEX_API_KEY CODEX_HOME OPENAI_BASE_URL CLAUDECODE CLAUDE_CODE_ENTRYPOINT \
             CLAUDE_CONFIG_DIR AH_REQUEST_CAPTURE AH_REQUEST_CAPTURE_ACTIVE \
             AH_NOTIFICATION_SOCKET LLM_API_PROXY STACKABLE_HOOKS_LOG RUST_LOG\n",
        );
        // Neither are the caller's own Agent Harbor session variables (its
        // session id, recorder and notification sockets, log file under the
        // real data directory) when the tests run inside an `ah` session.
        // `env` rather than `compgen -e`, which a bash built without
        // programmable completion lacks. The test-suite identity
        // (`AH_TEST_SUITE_*`) stays: it is what binds the daemon this launch
        // auto-starts to the test run, so that it ends with the run
        // (`specs/Auto-Daemonization.md` § "Test-run binding").
        script.push_str(
            "for v in $(env | sed -n 's/^\\(\\(AH\\|CLAUDE_CODE\\)_[A-Za-z0-9_]*\\)=.*/\\1/p' \
             | grep -v '^AH_TEST_SUITE_'); do unset \"$v\"; done\n",
        );
        for (key, value) in &vars {
            script.push_str(&format!("export {key}={}\n", quote(value)));
        }
        // Nor is that session's command-trace shim, which `ah` would keep in
        // the agent's `LD_PRELOAD` beside its own. `unset` cannot remove it:
        // the shim is loaded into this shell (tmux inherited it from the
        // test), and its exec hook names it again in the `LD_PRELOAD` of
        // every program the shell starts. `env -u` can: it starts `ah` with
        // `execvp`, whose environment no shim hook rewrites.
        let mut command = vec![
            "env".to_string(),
            "-u".into(),
            "LD_PRELOAD".into(),
            quote(env!("CARGO_BIN_EXE_ah")),
            launcher.to_string(),
            "--no-sandbox".into(),
            "--working-copy".into(),
            "in-place".into(),
            "--fs-snapshots".into(),
            "disable".into(),
        ];
        command.extend(extra_args.iter().map(|arg| quote(arg)));
        command.push("--".into());
        command.extend(agent_args.iter().map(|arg| quote(arg)));
        script.push_str(&format!(
            "{} 2>{}\n",
            command.join(" "),
            quote(&self.root.path().join("ah.stderr").display().to_string())
        ));
        // On a line of its own: an agent that ends mid-line (Claude Code's
        // footer) would otherwise wrap the marker across two screen lines.
        script.push_str("status=$?\nprintf '\\r\\nAH-EXITED %s\\n' \"$status\"\nsleep 600\n");
        let path = self.root.path().join("launch.sh");
        std::fs::write(&path, script).expect("write launch script");
        format!("bash {}", quote(&path.display().to_string()))
    }
}

/// The command-trace shim the sessions preload: the one the nextest setup
/// script built (`AH_CMDTRACE_SHIM`, also a way to test another build), else
/// the one in the target directory.
fn command_trace_shim() -> Option<PathBuf> {
    std::env::var_os("AH_CMDTRACE_SHIM")
        .map(PathBuf::from)
        .or_else(|| ah_test_paths::find_shared_library("ah_command_trace_shim"))
}

/// The `--ah-lite` composition's isolation flag, for the caller's HOME.
const HOST_HOME: &[&str] = &["--home-isolation", "host"];

/// `keys:ah-leader`'s default, as a tmux key name: `C-^` sends 0x1E
/// (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ2).
const LEADER: &str = "C-^";
/// The live recorder's leader caption, the `{leader}` widget and the default
/// template's text `then` (LRK-AREQ5; `specs/Session-Viewer-Status-Bar.md`
/// SVSB-AREQ14 and SVSB-AREQ20, shown in both views of the live recorder).
/// tmux sets `TERM_PROGRAM` to `tmux`, so the caption names the plain form
/// (LRK-AREQ2).
const LEADER_CAPTION: &str = "Ctrl+6 then";

/// A stand-in agent: enables bracketed paste, puts its terminal in raw mode
/// and appends every byte it reads, as two hex digits, to `$UXFIX_BYTES`.
const BYTE_LOGGER: &str = r#"#!/usr/bin/env bash
printf '\033[?2004h'
echo "BYTE-LOGGER READY"
# Raw mode (no ICRNL, no ISIG), one byte per read(2). Not bash's `read`,
# which sets up its own terminal mode (with ICRNL) while it waits.
stty raw -echo
while true; do
  b=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n')
  [ -n "$b" ] || break
  printf '%s ' "$b" >> "$UXFIX_BYTES"
  printf 'got %s\r\n' "$b"
done
"#;

fn read_bytes(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn wait_for_bytes(path: &Path, log: &mut TestLog, what: &str, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let bytes = read_bytes(path);
        if bytes.contains(expected) {
            log.line(format!("{what}: ok ({bytes})"));
            return;
        }
        if Instant::now() > deadline {
            log.line(format!("{what}: MISSING {expected:?} in {bytes:?}"));
            panic!(
                "{what}: the agent's PTY never received {expected:?}; it received {bytes:?}; \
                 log: {}",
                log.path.display()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn recorder_delivers_keys_to_the_agent_pty() {
    if !tmux_available() {
        eprintln!("SKIP recorder_delivers_keys_to_the_agent_pty: tmux is not installed");
        return;
    }
    let mut log = TestLog::new("recorder_delivers_keys_to_the_agent_pty");
    let world = World::new();
    let agent = world.root.path().join("byte-logger");
    std::fs::write(&agent, BYTE_LOGGER).expect("write stand-in");
    std::fs::set_permissions(&agent, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod stand-in");
    let bytes = world.root.path().join("bytes");
    std::fs::write(&bytes, "").expect("bytes file");
    let script = world.launch_script(
        "claude",
        HOST_HOME,
        &[],
        &[
            ("AH_CLAUDE_BINARY", agent.display().to_string()),
            ("UXFIX_BYTES", bytes.display().to_string()),
        ],
    );
    let tmux = TmuxServer::start(world.root.path(), "bytes", &script);
    tmux.wait_for(&mut log, "the stand-in is ready", |screen| {
        screen.contains("BYTE-LOGGER READY") || screen.contains("AH-EXITED")
    });
    assert!(
        !tmux.screen().contains("AH-EXITED"),
        "ah ended before any key"
    );
    std::thread::sleep(Duration::from_millis(500));

    let mut seen = 0;
    let mut expect = |log: &mut TestLog, what: &str, keys: &dyn Fn(), expected: &str| {
        keys();
        wait_for_bytes(&bytes, log, what, expected);
        let now = read_bytes(&bytes);
        assert!(now.len() > seen, "{what}: no new bytes");
        seen = now.len();
    };
    // The first key of the session is Esc, and it reaches the agent; so does
    // a second one right after it (HL22: Esc is the agent's on every press,
    // the recorder arms nothing and closes nothing).
    expect(&mut log, "first Esc", &|| tmux.keys(&["Escape"]), "1b ");
    std::thread::sleep(Duration::from_millis(300));
    expect(&mut log, "second Esc", &|| tmux.keys(&["Escape"]), "1b 1b ");
    std::thread::sleep(AFTER_ESC);
    let screen = tmux.screen();
    assert!(
        !screen.contains("AH-EXITED") && !screen.contains("Press ESC again"),
        "a double Esc must stay the agent's, with no prompt of the recorder's; screen:\n{screen}"
    );
    // `specs/ah-agent-record.md` §6.0.5 LRK-AREQ5: the status row names the
    // leader (the close key is one of its followers).
    assert!(
        screen.contains(LEADER_CAPTION),
        "the status row names the leader; screen:\n{screen}"
    );
    expect(
        &mut log,
        "Down",
        &|| tmux.keys(&["Down"]),
        "1b 1b 1b 5b 42 ",
    );
    expect(&mut log, "Enter", &|| tmux.keys(&["Enter"]), "1b 5b 42 0d ");
    expect(&mut log, "C-m", &|| tmux.keys(&["C-m"]), "1b 5b 42 0d 0d ");
    // Alt+x: ESC followed by the key, in one piece.
    expect(&mut log, "Alt+x", &|| tmux.keys(&["M-x"]), "0d 0d 1b 78 ");
    expect(&mut log, "Esc", &|| tmux.keys(&["Escape"]), "1b 78 1b ");
    expect(&mut log, "Ctrl-C", &|| tmux.keys(&["C-c"]), "1b 78 1b 03 ");
    // A bracketed paste: the agent enabled ESC[?2004h, so the text arrives
    // wrapped in ESC[200~ … ESC[201~ in one piece, its line breaks inside.
    expect(
        &mut log,
        "paste",
        &|| tmux.paste("ab\ncd"),
        // The end marker: ESC [ 2 0 1 ~
        "1b 5b 32 30 31 7e ",
    );
    let after_paste = read_bytes(&bytes);
    let tail = after_paste.rsplit("1b 5b 32 30 30 7e ").next().unwrap_or_default();
    assert!(
        tail.starts_with("61 62 0d 63 64 1b 5b 32 30 31 7e ")
            || tail.starts_with("61 62 0a 63 64 1b 5b 32 30 31 7e "),
        "the paste must arrive bracketed with its line break inside: {tail:?}; log: {}",
        log.path.display()
    );

    // The leader, then `keys:close-session-to-dashboard` (F10), closes the
    // recorder; neither key is written to the agent (§6.0.5 LRK-AREQ3).
    assert!(
        !tmux.screen().contains("AH-EXITED"),
        "the session ended before leader F10"
    );
    tmux.keys(&[LEADER, "F10"]);
    tmux.wait_for(&mut log, "leader F10 closes the recorder", |screen| {
        screen.contains("AH-EXITED")
    });
    assert_eq!(
        read_bytes(&bytes),
        after_paste,
        "leader F10 is the recorder's, never the agent's; log: {}",
        log.path.display()
    );
}

/// A stand-in agent for the live runtime UI switch: prints a marker, then
/// prints a second marker each time the file `$SWITCH_TRIGGER` appears
/// (removing it), so the test can make the agent produce output while the
/// Agent Activity view hides the native terminal. Every byte it receives on
/// its terminal is reported as `GOT-KEY[<byte>]`, so the test sees which keys
/// reached the agent.
const SWITCH_AGENT: &str = r#"#!/usr/bin/env bash
stty -echo -icanon
echo "LIVE-SWITCH-START"
while true; do
  if [ -e "$SWITCH_TRIGGER" ]; then
    rm -f "$SWITCH_TRIGGER"
    echo "PRINTED-WHILE-ACTIVITY-SHOWN"
  fi
  if IFS= read -r -s -t 0.2 -n 1 key; then
    printf 'GOT-KEY[%q]\n' "$key"
  fi
done
"#;

/// The live recorder offers the runtime switch to the Agent Activity view
/// (`specs/ah-agent-record.md` §6.0.2) behind the leader: the native view's
/// status row names the leader and has no switch affordance
/// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ4), and, the launch taking
/// no snapshots, no changes segment (SVSB-AREQ1). Leader F4 flips to the
/// Agent Activity view, whose status row names the recorded agent
/// ("F4 Switch to Claude TUI"), and leader F4 again flips back to the agent's terminal with nothing lost: the
/// marker printed before the switch and the output the agent produced while
/// the Activity view was shown are both on the screen. F10 still closes the
/// session afterwards. Neither F4 press reaches the agent, while a key typed
/// on its terminal does. Before the fix the live viewer showed no affordance
/// and F4 did nothing.
///
/// Stand-in, and why: the switch is the recorder's, independent of the
/// agent; a script that prints on demand makes "output produced while the
/// other view was shown" deterministic. The launch is the fleet's `ah claude
/// --no-sandbox --working-copy in-place --fs-snapshots disable
/// --home-isolation host` composition, so the recorded agent is Claude.
#[test]
fn recorder_live_view_switches_to_agent_activity_and_back() {
    let name = "recorder_live_view_switches_to_agent_activity_and_back";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let mut log = TestLog::new(name);
    let world = World::new();
    let agent = world.root.path().join("switch-agent");
    std::fs::write(&agent, SWITCH_AGENT).expect("write stand-in");
    std::fs::set_permissions(&agent, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod stand-in");
    let trigger = world.root.path().join("switch-trigger");
    let script = world.launch_script(
        "claude",
        HOST_HOME,
        &[],
        &[
            ("AH_CLAUDE_BINARY", agent.display().to_string()),
            ("SWITCH_TRIGGER", trigger.display().to_string()),
        ],
    );
    let tmux = TmuxServer::start(world.root.path(), "uiswitch", &script);
    tmux.wait_for(&mut log, "the stand-in printed its marker", |screen| {
        screen.contains("LIVE-SWITCH-START") || screen.contains("AH-EXITED")
    });
    assert!(
        !tmux.screen().contains("AH-EXITED"),
        "ah ended before the switch; log: {}",
        log.path.display()
    );

    // The native view's status row names the leader, whose follower is the
    // switch (§6.0.5 LRK-AREQ5), and shows no switch affordance (SVSB-AREQ4);
    // the launch runs with `--fs-snapshots disable`, so it shows no changes
    // segment either (SVSB-AREQ1). The halts segment proves the row is drawn.
    let screen = tmux.wait_for(
        &mut log,
        "the native status row names the leader",
        |screen| screen.contains(LEADER_CAPTION) && screen.contains("halts prevented"),
    );
    for gone in ["Switch to AH TUI", "changes recorded"] {
        assert!(
            !screen.contains(gone),
            "the live status row shows no `{gone}`; screen:\n{screen}"
        );
    }

    // Leader F4 flips to the Agent Activity view, whose affordance names the
    // agent. Its row names the leader too: both views of the live recorder
    // show the same row, the caption included
    // (`specs/Session-Viewer-Status-Bar.md`, "Its leader caption is shown in
    // both"), so only the affordance tells the views apart.
    tmux.press_keys_until(
        &mut log,
        "leader F4 shows the Agent Activity view",
        &[LEADER, "F4"],
        |screen| screen.contains("F4 Switch to Claude TUI"),
    );

    // The agent keeps running and printing while its terminal is hidden.
    std::fs::write(&trigger, "").expect("write trigger");
    let deadline = Instant::now() + Duration::from_secs(15);
    while trigger.exists() {
        assert!(
            Instant::now() < deadline,
            "the stand-in never consumed its trigger; log: {}",
            log.path.display()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(500));
    let screen = tmux.screen();
    log.line(format!(
        "== Activity view after the hidden output\n{screen}"
    ));
    assert!(
        screen.contains("Switch to Claude TUI") && !screen.contains("AH-EXITED"),
        "the Activity view stays while the agent prints; screen:\n{screen}\nlog: {}",
        log.path.display()
    );

    // Leader F4 flips back: the native terminal shows what it showed before
    // and what the agent printed meanwhile.
    tmux.press_keys_until(
        &mut log,
        "leader F4 returns to the agent's terminal",
        &[LEADER, "F4"],
        |screen| {
            screen.contains(LEADER_CAPTION)
                && !screen.contains("Switch to Claude TUI")
                && screen.contains("LIVE-SWITCH-START")
                && screen.contains("PRINTED-WHILE-ACTIVITY-SHOWN")
        },
    );

    // Typing on the agent's terminal still reaches the agent, and neither
    // leader F4 press did: a follower is the recorder's, never the agent's.
    let screen = tmux.press_until(&mut log, "x reaches the agent", "x", |screen| {
        screen.contains("GOT-KEY[x]")
    });
    assert_eq!(
        screen.matches("GOT-KEY[").count(),
        screen.matches("GOT-KEY[x]").count(),
        "only the typed x reached the agent, not the leader F4 presses; screen:\n{screen}"
    );

    tmux.keys(&[LEADER, "F10"]);
    tmux.wait_for(&mut log, "leader F10 closes the recorder", |screen| {
        screen.contains("AH-EXITED")
    });
}

/// A stand-in agent that reports the size of its terminal (`stty size`: rows,
/// then columns) when it starts and on every SIGWINCH, under a line that
/// starts with a marker, and runs until it is ended.
const SIZE_AGENT: &str = r#"#!/usr/bin/env bash
report() { printf 'AGENT-SIZE %s\r\n' "$(stty size)"; }
trap report WINCH
printf 'COLUMN-ZERO-PROBE\r\n'
report
while true; do sleep 0.2; done
"#;

/// The `AGENT-SIZE <rows> <cols>` reports on `screen`, in order.
fn agent_size_reports(screen: &str) -> Vec<String> {
    screen
        .lines()
        .filter_map(|line| line.trim().strip_prefix("AGENT-SIZE "))
        .map(|size| size.trim().to_owned())
        .collect()
}

/// The live viewer gives the agent's terminal the whole pane: every column,
/// and every row but the status bar's, at the start and after the pane is
/// resized. Nothing is drawn beside the agent's output, so its lines start at
/// the pane's first column. The snapshot-indicator gutter that took two
/// columns (and four more of padding nothing drew) is retired
/// (`issues/2026-10-31-the-session-viewer-reserves-a-gutter-column-for-retired-snapshot-indicators.org`,
/// `specs/ah-agent-record.md` §3 and §6). Fails before that change: the
/// agent's PTY was 134 columns wide in a 140-column pane, its lines started
/// at the third column, and a resize gave it the status bar's row too.
#[test]
fn recorder_gives_the_agent_the_whole_pane() {
    let name = "recorder_gives_the_agent_the_whole_pane";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let mut log = TestLog::new(name);
    let world = World::new();
    let agent = world.root.path().join("size-agent");
    std::fs::write(&agent, SIZE_AGENT).expect("write stand-in");
    std::fs::set_permissions(&agent, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod stand-in");
    let script = world.launch_script(
        "claude",
        HOST_HOME,
        &[],
        &[("AH_CLAUDE_BINARY", agent.display().to_string())],
    );
    // A 140x40 pane (`TmuxServer::start`).
    let tmux = TmuxServer::start(world.root.path(), "size", &script);
    let screen = tmux.wait_for(&mut log, "the stand-in reported its size", |screen| {
        !agent_size_reports(screen).is_empty() || screen.contains("AH-EXITED")
    });
    assert_eq!(
        agent_size_reports(&screen),
        ["39 140"],
        "the agent's PTY is the pane's width, and its height but the status bar's row; \
         screen:\n{screen}\nlog: {}",
        log.path.display()
    );
    assert!(
        screen.lines().any(|line| line.starts_with("COLUMN-ZERO-PROBE")),
        "the agent's output starts at the pane's first column, with no column beside it; \
         screen:\n{screen}\nlog: {}",
        log.path.display()
    );

    let status = tmux
        .command()
        .args(["resize-window", "-t", "t", "-x", "120", "-y", "30"])
        .status()
        .expect("tmux resize-window");
    assert!(status.success(), "tmux resize-window");
    let screen = tmux.wait_for(&mut log, "the stand-in reported its new size", |screen| {
        agent_size_reports(screen).len() >= 2 || screen.contains("AH-EXITED")
    });
    assert_eq!(
        agent_size_reports(&screen).last().map(String::as_str),
        Some("29 120"),
        "a resized pane resizes the agent's PTY to the same area: its width, and its \
         height but the status bar's row; screen:\n{screen}\nlog: {}",
        log.path.display()
    );

    tmux.keys(&[LEADER, "F10"]);
    tmux.wait_for(&mut log, "the launch ends", |screen| {
        screen.contains("AH-EXITED")
    });
}

/// A stand-in agent with agy's alternate-screen shape (HL19,
/// `specs/ah-agent-record.md` § 7.2): a line on the main screen, then the
/// sign-in interstitial on the alternate screen, then the leave and the
/// session drawn from the cursor the leave restores, clearing only from
/// there down. It then runs until the file `$HL19_DONE` exists, so the pane
/// can be read while it runs.
const ALT_SCREEN_AGENT: &str = r#"#!/usr/bin/env bash
printf 'HL19 MAIN LINE\r\n'
printf '\033[?1049h\033[H\033[2J'
printf 'Welcome to the Antigravity CLI. You are currently not signed in.\r\nSigning in...\r\n'
sleep 1
printf '\033[?1049l'
printf 'HL19 SESSION READY >\033[J'
while [ ! -e "$HL19_DONE" ]; do sleep 0.2; done
"#;

/// The headless mirror (`--no-viewer`) emulates an agent's alternate-screen
/// leave on the pane, as the session viewer does (HL19): the pane shows the
/// main screen's line and the session under it, never the interstitial,
/// and tmux was never put on its alternate screen (`#{alternate_on}` stays
/// 0, so the pane keeps its scrollback for copy-mode). The interstitial's
/// last frame is in the pane's history (tmux's `scroll-on-clear`). Fails
/// with the leave ignored, as before HL19.
///
/// Stand-in, and why: the exact byte shape (a leave, then a clear from the
/// cursor down only) is what leaves the banner; the real agy, which needs a
/// login, is checked by `held_login_remote_launch_e2e`.
#[test]
fn headless_mirror_leaves_no_alternate_screen_banner_in_the_pane() {
    let name = "headless_mirror_leaves_no_alternate_screen_banner";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let mut log = TestLog::new(name);
    let world = World::new();
    let agent = world.root.path().join("alt-screen-agent");
    std::fs::write(&agent, ALT_SCREEN_AGENT).expect("write stand-in");
    std::fs::set_permissions(&agent, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod stand-in");
    let done = world.root.path().join("hl19-done");
    let script = world.launch_script(
        "claude",
        &["--home-isolation", "host", "--no-viewer"],
        &[],
        &[
            ("AH_CLAUDE_BINARY", agent.display().to_string()),
            ("HL19_DONE", done.display().to_string()),
        ],
    );
    let tmux = TmuxServer::start(world.root.path(), "hl19", &script);
    // A headless launch shows nothing until the agent draws, and on a busy
    // host its startup took over a minute; wait longer than SCREEN_TIMEOUT.
    let screen = tmux
        .wait_until(
            Duration::from_secs(240),
            |_| {},
            |screen| screen.contains("HL19 SESSION READY") || screen.contains("AH-EXITED"),
        )
        .unwrap_or_else(|screen| {
            log.line(format!("== the stand-in's session: TIMEOUT\n{screen}"));
            panic!(
                "timed out waiting for the stand-in's session; screen:\n{screen}\nstderr: {}",
                std::fs::read_to_string(world.root.path().join("ah.stderr")).unwrap_or_default()
            )
        });
    assert!(
        !screen.contains("AH-EXITED"),
        "ah ended before the session; screen:\n{screen}\nstderr: {}",
        std::fs::read_to_string(world.root.path().join("ah.stderr")).unwrap_or_default()
    );
    // Let any late output land before the pane is judged.
    std::thread::sleep(Duration::from_millis(500));
    let screen = tmux.screen();
    log.line(format!("== the pane\n{screen}"));
    assert!(
        !screen.contains("not signed in") && !screen.contains("Signing in"),
        "the interstitial is not on the pane; screen:\n{screen}\nlog: {}",
        log.path.display()
    );
    let main = screen.lines().position(|line| line.contains("HL19 MAIN LINE"));
    let session = screen.lines().position(|line| line.contains("HL19 SESSION READY"));
    assert!(
        matches!((main, session), (Some(main), Some(session)) if session == main + 1),
        "the main screen's line is back, the session right under it; screen:\n{screen}"
    );
    let alternate_on = tmux
        .command()
        .args(["display-message", "-p", "-t", "t", "#{alternate_on}"])
        .reliable_output()
        .expect("tmux display-message");
    assert_eq!(
        String::from_utf8_lossy(&alternate_on.stdout).trim(),
        "0",
        "the pane stays on tmux's main screen"
    );
    let history = tmux
        .command()
        .args(["capture-pane", "-p", "-t", "t", "-S", "-", "-E", "-1"])
        .reliable_output()
        .expect("tmux capture-pane history");
    let history = String::from_utf8_lossy(&history.stdout);
    log.line(format!("== the pane's history\n{history}"));
    assert!(
        history.contains("not signed in"),
        "the interstitial's last frame is in the pane's history; history:\n{history}"
    );
    // End the stand-in, so the recorder ends on its own.
    std::fs::write(&done, "").expect("signal the stand-in");
    tmux.wait_for(&mut log, "the launch ends", |screen| {
        screen.contains("AH-EXITED")
    });
}

/// A stand-in agent that reports its parent (the capture wrapper, which starts
/// it) and where the wrapper's notification socket is
/// (`$AH_NOTIFICATION_SOCKET`, which the recorder hands to the agent and the
/// wrapper binds), then waits until `$LOG_LEAK_DONE` appears. It answers the
/// launcher's `--version` probe at once.
const SOCKET_REPORTING_AGENT: &str = r#"#!/usr/bin/env bash
if [ "${1:-}" = "--version" ]; then echo "2.0.0 (Claude Code)"; exit 0; fi
printf '%s' "$PPID" > "$LOG_LEAK_SOCKET.parent"
printf '%s' "${AH_NOTIFICATION_SOCKET:-}" > "$LOG_LEAK_SOCKET.tmp"
mv "$LOG_LEAK_SOCKET.tmp" "$LOG_LEAK_SOCKET"
echo "LOG-LEAK AGENT READY"
while [ ! -e "$LOG_LEAK_DONE" ]; do sleep 0.1; done
echo "LOG-LEAK AGENT DONE"
"#;

/// Every `*.log` file under `dir`, with its contents.
fn log_files_under(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "log") {
                found.push((
                    path.clone(),
                    String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default()).into_owned(),
                ));
            }
        }
    }
    found
}

/// The capture wrapper (`llm-api-proxy raw-tls-mitm-launch
/// --inherit-child-stdio`) runs in the agent's terminal, between `ah agent
/// start` and the agent, so its own log must go to the log file and never to
/// that terminal, where the agent's TUI is drawn (`specs/LLM-Request-Capture.md`
/// § "The wrapper's own log"). A fleet `ai --ah-lite` Claude Code session
/// showed `ERROR llm_api_proxy::notification_socket: Error handling
/// notification client: Broken pipe (os error 32)` twice on top of Claude
/// Code's prompt: a notification client had disconnected, the wrapper logged
/// it as an error, and its log went to its stdout, the agent's PTY.
///
/// Only `ERROR` records showed because the recorder runs its child with
/// `RUST_LOG=error` (`ah_recorder::pty::apply_recorded_child_logging_defaults`),
/// which the wrapper inherits.
///
/// The launch is the `--ah-lite` composition in a private tmux pane. Notification
/// clients connect to the wrapper's socket and close at once, so the wrapper's
/// greeting goes to a closed peer (`EPIPE`); then a thread of the wrapper
/// panics (the test hook `AH_LLM_API_PROXY_TEST_PANIC_TRIGGER`). The wrapper,
/// whose stdout is the agent's terminal, logs to a file under the test's own
/// data directory, at its own filter whatever `RUST_LOG` it inherited: the
/// file has the disconnect at `DEBUG` (not `ERROR`) and the panic, and the
/// pane has neither.
///
/// Stand-in, and why: the agent only has to report the socket's path and stay
/// running; the wrapper, the recorder and `ah agent start` are the real ones.
/// A real panic of the wrapper has no reliable trigger, hence the hook.
#[test]
fn capture_wrapper_logs_and_panics_reach_the_log_file_not_the_agents_terminal() {
    let name = "capture_wrapper_logs_and_panics_reach_the_log_file_not_the_agents_terminal";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let Some(proxy) = ah_test_paths::find_executable("llm-api-proxy") else {
        eprintln!("SKIP {name}: llm-api-proxy is not built");
        return;
    };
    if command_trace_shim().is_none() {
        eprintln!("SKIP {name}: the command-trace shim is not built");
        return;
    }
    let mut log = TestLog::new(name);
    let world = World::new();
    let agent = world.root.path().join("socket-agent");
    std::fs::write(&agent, SOCKET_REPORTING_AGENT).expect("write stand-in");
    std::fs::set_permissions(&agent, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod stand-in");
    let socket_report = world.root.path().join("socket-path");
    let done = world.root.path().join("log-leak-done");
    let panic_trigger = world.root.path().join("panic-now");
    // The logs land under the test's own data directory, never the caller's.
    let data_home = world.root.path().join("xdg-data");
    let script = world.launch_script(
        "claude",
        HOST_HOME,
        &[],
        &[
            ("AH_CLAUDE_BINARY", agent.display().to_string()),
            ("LOG_LEAK_SOCKET", socket_report.display().to_string()),
            ("LOG_LEAK_DONE", done.display().to_string()),
            (
                "AH_LLM_API_PROXY_TEST_PANIC_TRIGGER",
                panic_trigger.display().to_string(),
            ),
            ("XDG_DATA_HOME", data_home.display().to_string()),
            (
                "XDG_STATE_HOME",
                world.root.path().join("xdg-state").display().to_string(),
            ),
        ],
    );
    let tmux = TmuxServer::start(world.root.path(), "logleak", &script);
    tmux.wait_for(&mut log, "the stand-in is ready", |screen| {
        screen.contains("LOG-LEAK AGENT READY") || screen.contains("AH-EXITED")
    });
    let stderr =
        || std::fs::read_to_string(world.root.path().join("ah.stderr")).unwrap_or_default();
    assert!(
        !tmux.screen().contains("AH-EXITED"),
        "ah ended before the session; stderr: {}",
        stderr()
    );
    let socket = std::fs::read_to_string(&socket_report).expect("the stand-in reports the socket");
    assert!(
        !socket.is_empty(),
        "the recorder hands the agent a notification socket; stderr: {}",
        stderr()
    );
    // The wrapper binds the socket before it starts the agent.
    let mut disconnects = 0;
    for _ in 0..3 {
        match std::os::unix::net::UnixStream::connect(&socket) {
            Ok(client) => {
                drop(client);
                disconnects += 1;
            }
            Err(error) => log.line(format!("connect {socket}: {error}")),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(
        disconnects > 0,
        "the capture wrapper binds the notification socket {socket}; log: {}",
        log.path.display()
    );

    // The wrapper is the stand-in's parent, and shares its terminal.
    let wrapper = std::fs::read_to_string(world.root.path().join("socket-path.parent"))
        .expect("the stand-in reports its parent")
        .trim()
        .to_string();
    let proc_dir = PathBuf::from("/proc").join(&wrapper);
    let cmdline = std::fs::read(proc_dir.join("cmdline")).unwrap_or_default();
    let cmdline = String::from_utf8_lossy(&cmdline).replace('\0', " ");
    let environ = std::fs::read(proc_dir.join("environ")).unwrap_or_default();
    let rust_log = String::from_utf8_lossy(&environ)
        .split('\0')
        .find_map(|entry| entry.strip_prefix("RUST_LOG=").map(str::to_string));
    let descriptors: Vec<PathBuf> = std::fs::read_dir(proc_dir.join("fd"))
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| std::fs::read_link(entry.path()).ok())
                .collect()
        })
        .unwrap_or_default();
    let stdout_target = std::fs::read_link(proc_dir.join("fd/1")).unwrap_or_default();
    log.line(format!(
        "== wrapper {wrapper}: {cmdline}\nRUST_LOG={rust_log:?}\nstdout -> {}\nfds: {descriptors:?}",
        stdout_target.display()
    ));

    // A thread of the wrapper panics while the agent runs.
    std::fs::write(&panic_trigger, "").expect("trigger the wrapper's panic");
    // Give the wrapper time to log the disconnects and the panic (its file
    // writer is asynchronous) and the pane time to show anything it printed.
    std::thread::sleep(Duration::from_secs(4));
    let screen = tmux.screen();
    log.line(format!("== the pane\n{screen}"));
    let log_files = log_files_under(world.root.path());
    let disconnect_lines: Vec<String> = log_files
        .iter()
        .flat_map(|(path, text)| {
            text.lines()
                .filter(|line| {
                    line.contains("notification_socket")
                        && (line.contains("Broken pipe") || line.contains("disconnected"))
                })
                .map(|line| format!("{}: {line}", path.display()))
                .collect::<Vec<_>>()
        })
        .collect();
    let panic_lines: Vec<String> = log_files
        .iter()
        .flat_map(|(path, text)| {
            text.lines()
                .filter(|line| line.contains("injected capture-wrapper panic"))
                .map(|line| format!("{}: {line}", path.display()))
                .collect::<Vec<_>>()
        })
        .collect();
    for (path, text) in &log_files {
        log.line(format!("== {} ({} bytes)", path.display(), text.len()));
    }
    log.line(format!("== panic records\n{}", panic_lines.join("\n")));
    log.line(format!(
        "== disconnect records\n{}",
        disconnect_lines.join("\n")
    ));
    std::fs::write(&done, "").expect("signal the stand-in");

    // Every failed expectation is reported at once.
    let mut failures = Vec::new();
    if !(cmdline.contains("raw-tls-mitm-launch") && cmdline.contains("--inherit-child-stdio")) {
        failures.push("the stand-in runs under the capture wrapper, on its stdio".to_string());
    }
    if !stdout_target.starts_with("/dev/pts") {
        failures.push("the wrapper's stdout is the agent's terminal".to_string());
    }
    for leaked in [
        "llm_api_proxy",
        "Broken pipe",
        "notification client",
        "panicked",
        "injected capture-wrapper panic",
        " ERROR ",
        " INFO ",
        " DEBUG ",
    ] {
        if screen.contains(leaked) {
            failures.push(format!(
                "the wrapper's {leaked:?} is on the agent's terminal"
            ));
        }
    }
    // Its log is a file of the test's own data directory: the writer holds
    // that file's rotation lock.
    if !descriptors.iter().any(|target| {
        target.starts_with(world.root.path()) && target.to_string_lossy().ends_with(".log.lock")
    }) {
        failures.push("the wrapper logs to a file under the test's data directory".to_string());
    }
    // The recorder pins its child's `RUST_LOG` to `error`
    // (`ah_recorder::pty::apply_recorded_child_logging_defaults`), for the
    // terminal; the wrapper inherits it and, logging to a file, ignores it.
    if rust_log.as_deref() != Some("error") {
        failures.push(format!(
            "the wrapper inherits the recorder's RUST_LOG=error, got {rust_log:?}"
        ));
    }
    if disconnect_lines.iter().any(|line| line.contains("ERROR")) {
        failures.push("a notification client's disconnect is logged as an error".to_string());
    }
    if !disconnect_lines.iter().any(|line| line.contains("DEBUG")) {
        failures
            .push("the log file records the notification client's disconnect at DEBUG".to_string());
    }
    if !panic_lines.iter().any(|line| line.contains("ERROR")) {
        // The panic trigger is compiled only into a build with debug
        // assertions: a release `llm-api-proxy` never panics here.
        failures.push(format!(
            "the log file records the wrapper's panic (the test hook needs {} built with \
             debug assertions)",
            proxy.display()
        ));
    }
    assert!(
        failures.is_empty(),
        "{}\nscreen:\n{screen}\nlog: {}",
        failures.join("\n"),
        log.path.display()
    );
    tmux.wait_for(&mut log, "the launch ends", |screen| {
        screen.contains("AH-EXITED")
    });
}

/// Claude Code's own record of a user who has run it before: onboarding done,
/// no login, this folder not yet trusted.
fn seed_claude_home(home: &Path) {
    std::fs::write(
        home.join(".claude.json"),
        r#"{"numStartups":3,"hasCompletedOnboarding":true,"lastOnboardingVersion":"2.1.300","theme":"dark","bypassPermissionsModeAccepted":true,"autoUpdates":false,"fullscreenUpsellSeenCount":3,"fullscreenDownsellSeenCount":5}"#,
    )
    .expect("seed .claude.json");
}

const PASTE: &str = "uxfix paste line one\nuxfix paste line two\nuxfix paste line three";

fn pasted_as_one_multiline_input(screen: &str) -> bool {
    [
        "uxfix paste line one",
        "uxfix paste line two",
        "uxfix paste line three",
    ]
    .iter()
    .all(|line| screen.contains(line))
}

#[test]
fn real_claude_tui_accepts_keys_through_the_recorder() {
    let name = "real_claude_tui_accepts_keys_through_the_recorder";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let Some(claude) = agent_binary("AH_CLAUDE_BINARY", "claude") else {
        eprintln!("SKIP {name}: Claude Code is not installed (AH_CLAUDE_BINARY or claude on PATH)");
        return;
    };
    let mut log = TestLog::new(name);
    log.line(format!("claude: {}", claude.display()));
    let world = World::new();
    seed_claude_home(&world.home());
    let script = world.launch_script(
        "claude",
        HOST_HOME,
        &["--dangerously-skip-permissions"],
        &[("AH_CLAUDE_BINARY", claude.display().to_string())],
    );
    let tmux = TmuxServer::start(world.root.path(), "claude", &script);

    // Folder trust: Down moves to "Yes", Enter confirms it.
    tmux.wait_for(&mut log, "the trust dialog", |screen| {
        screen.contains("Yes, I trust this folder")
    });
    tmux.press_until(&mut log, "Down selects Yes", "Down", |screen| {
        screen.contains("❯ Yes, I trust this folder")
    });
    tmux.press_until(
        &mut log,
        "Enter confirms the trust dialog",
        "Enter",
        |screen| {
            !screen.contains("Yes, I trust this folder") && screen.contains("bypass permissions")
        },
    );

    // Esc cancels the model picker.
    tmux.type_text("/model");
    std::thread::sleep(Duration::from_millis(500));
    tmux.press_until(&mut log, "/model opens the picker", "Enter", |screen| {
        screen.contains("Select model")
    });
    tmux.press_until(&mut log, "Esc cancels the picker", "Escape", |screen| {
        !screen.contains("Select model") && screen.contains("Kept model as")
    });
    std::thread::sleep(AFTER_ESC);

    // A bracketed paste is one multi-line input; Ctrl-C clears it.
    tmux.paste(PASTE);
    tmux.wait_for(
        &mut log,
        "the paste arrives as one input",
        pasted_as_one_multiline_input,
    );
    tmux.press_until(&mut log, "Ctrl-C clears the input", "C-c", |screen| {
        !screen.contains("uxfix paste line") && !screen.contains("AH-EXITED")
    });
}

#[test]
fn real_codex_tui_accepts_keys_through_the_recorder() {
    let name = "real_codex_tui_accepts_keys_through_the_recorder";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let Some(codex) = agent_binary("AH_CODEX_BINARY", "codex") else {
        eprintln!("SKIP {name}: Codex is not installed (AH_CODEX_BINARY or codex on PATH)");
        return;
    };
    let mut log = TestLog::new(name);
    log.line(format!("codex: {}", codex.display()));
    let world = World::new();
    // A dummy API key login, so Codex starts at its composer; it is never
    // used, because no prompt is submitted.
    let codex_dir = world.home().join(".codex");
    std::fs::create_dir_all(&codex_dir).expect("mkdir .codex");
    std::fs::write(
        codex_dir.join("auth.json"),
        r#"{"auth_mode":"apikey","OPENAI_API_KEY":"sk-uxfix-dummy-not-a-key"}"#,
    )
    .expect("seed auth.json");
    let script = world.launch_script(
        "codex",
        HOST_HOME,
        &["--dangerously-bypass-approvals-and-sandbox"],
        &[("AH_CODEX_BINARY", codex.display().to_string())],
    );
    let tmux = TmuxServer::start(world.root.path(), "codex", &script);

    // Folder trust: the arrows move the selection, Enter confirms it. The
    // dialog's wording differs between Codex releases ("Trust and continue"
    // / "Quit" in 0.162, "Yes, continue" / "No, quit" in 0.154).
    let trust =
        |screen: &str| screen.contains("Trust and continue") || screen.contains("Yes, continue");
    tmux.wait_for(&mut log, "the trust dialog", trust);
    tmux.press_until(
        &mut log,
        "Down selects the second choice",
        "Down",
        |screen| screen.contains("› 2."),
    );
    tmux.press_until(&mut log, "Up selects the first choice", "Up", |screen| {
        screen.contains("› 1.")
    });
    tmux.press_until(
        &mut log,
        "Enter confirms the trust dialog",
        "Enter",
        |screen| !trust(screen) && screen.contains("OpenAI Codex"),
    );

    // A bracketed paste is one multi-line input; Ctrl-C clears it.
    tmux.paste(PASTE);
    tmux.wait_for(
        &mut log,
        "the paste arrives as one input",
        pasted_as_one_multiline_input,
    );
    tmux.press_until(&mut log, "Ctrl-C clears the input", "C-c", |screen| {
        !screen.contains("uxfix paste line") && !screen.contains("AH-EXITED")
    });

    // Esc closes the model picker.
    tmux.type_text("/model");
    std::thread::sleep(Duration::from_millis(500));
    tmux.press_until(&mut log, "/model opens the picker", "Enter", |screen| {
        screen.contains("Select Model")
    });
    tmux.press_until(&mut log, "Esc closes the picker", "Escape", |screen| {
        !screen.contains("Select Model") && screen.contains("OpenAI Codex")
    });
}

/// Claude Code's question about an `ANTHROPIC_API_KEY` its configuration has
/// not approved.
const API_KEY_QUESTION: &str = "Do you want to use this API key";

#[test]
fn real_claude_placeholder_launch_asks_no_api_key_question() {
    let name = "real_claude_placeholder_launch_asks_no_api_key_question";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let Some(claude) = agent_binary("AH_CLAUDE_BINARY", "claude") else {
        eprintln!("SKIP {name}: Claude Code is not installed (AH_CLAUDE_BINARY or claude on PATH)");
        return;
    };
    // The local stand-in endpoint. Nothing is sent to it (no prompt is
    // submitted); it only has to be an endpoint no real provider is behind.
    let endpoint = TcpListener::bind("127.0.0.1:0").expect("bind the stand-in endpoint");
    let url = format!("http://{}", endpoint.local_addr().expect("address"));
    for (label, isolation) in [("host", "host"), ("isolated", "isolated")] {
        let mut log = TestLog::new(&format!("{name}-{label}"));
        log.line(format!("claude: {}", claude.display()));
        let world = World::new();
        seed_claude_home(&world.home());
        let script = world.launch_script(
            "claude",
            &["--home-isolation", isolation, "--llm-api", &url],
            &["--dangerously-skip-permissions"],
            &[("AH_CLAUDE_BINARY", claude.display().to_string())],
        );
        let tmux = TmuxServer::start(world.root.path(), label, &script);
        let first = tmux.wait_for(&mut log, "the first screen", |screen| {
            screen.contains("Yes, I trust this folder")
                || screen.contains(API_KEY_QUESTION)
                || screen.contains("bypass permissions")
                || screen.contains("AH-EXITED")
        });
        if first.contains("Yes, I trust this folder") {
            tmux.press_until(&mut log, "Down selects Yes", "Down", |screen| {
                screen.contains("❯ Yes, I trust this folder")
            });
            tmux.press_until(
                &mut log,
                "Enter confirms the trust dialog",
                "Enter",
                |screen| !screen.contains("Yes, I trust this folder"),
            );
        }
        let screen = tmux.wait_for(&mut log, "the composer or the API key question", |screen| {
            screen.contains(API_KEY_QUESTION)
                || screen.contains("bypass permissions")
                || screen.contains("AH-EXITED")
        });
        assert!(
            !screen.contains(API_KEY_QUESTION) && screen.contains("bypass permissions"),
            "{label} HOME: Claude Code must start at its composer without asking about an \
             API key; screen:\n{screen}\nlog: {}",
            log.path.display()
        );
    }
}

/// A `config.toml` declaring one `UserPromptSubmit` hook the user never
/// trusted, so Codex opens its startup hooks review
/// (`codex-rs/tui/src/startup_hooks_review.rs`). No analytics or update
/// check: nothing leaves the host.
const CODEX_UNTRUSTED_HOOK_CONFIG: &str = "check_for_update_on_startup = false\n\n\
     [analytics]\nenabled = false\n\n\
     [[hooks.UserPromptSubmit]]\n[[hooks.UserPromptSubmit.hooks]]\n\
     type = \"command\"\ncommand = \"true\"\n";

/// Codex's startup hooks review.
const CODEX_HOOKS_REVIEW: &str = "Hooks need review";

/// The prompt the recorder showed under the double-Esc close it no longer
/// has (HL7, replaced by HL22).
const OLD_ESC_PROMPT: &str = "Press ESC again";

#[test]
fn real_codex_first_esc_closes_the_hooks_review() {
    let name = "real_codex_first_esc_closes_the_hooks_review";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let Some(codex) = agent_binary("AH_CODEX_BINARY", "codex") else {
        eprintln!("SKIP {name}: Codex is not installed (AH_CODEX_BINARY or codex on PATH)");
        return;
    };
    let mut log = TestLog::new(name);
    log.line(format!("codex: {}", codex.display()));
    let world = World::new();
    let codex_dir = world.home().join(".codex");
    std::fs::create_dir_all(&codex_dir).expect("mkdir .codex");
    std::fs::write(
        codex_dir.join("auth.json"),
        r#"{"auth_mode":"apikey","OPENAI_API_KEY":"sk-uxfix-dummy-not-a-key"}"#,
    )
    .expect("seed auth.json");
    std::fs::write(codex_dir.join("config.toml"), CODEX_UNTRUSTED_HOOK_CONFIG)
        .expect("seed config.toml");
    // The operator's command line: no agent arguments.
    let script = world.launch_script(
        "codex",
        HOST_HOME,
        &[],
        &[("AH_CODEX_BINARY", codex.display().to_string())],
    );
    let tmux = TmuxServer::start(world.root.path(), "hooks", &script);

    let trust =
        |screen: &str| screen.contains("Trust and continue") || screen.contains("Yes, continue");
    let first = tmux.wait_for(&mut log, "the trust dialog or the review", |screen| {
        trust(screen) || screen.contains(CODEX_HOOKS_REVIEW) || screen.contains("AH-EXITED")
    });
    if trust(&first) {
        tmux.press_until(
            &mut log,
            "Enter confirms the trust dialog",
            "Enter",
            |screen| !trust(screen),
        );
    }
    tmux.wait_for(&mut log, "the hooks review", |screen| {
        screen.contains(CODEX_HOOKS_REVIEW) || screen.contains("AH-EXITED")
    });
    // Give the review a moment to read keys, then press Esc exactly once.
    std::thread::sleep(Duration::from_millis(1500));
    tmux.keys(&["Escape"]);
    let deadline = Instant::now() + Duration::from_secs(15);
    let screen = loop {
        let screen = tmux.screen();
        if !screen.contains(CODEX_HOOKS_REVIEW) || Instant::now() > deadline {
            break screen;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    log.line(format!("== after one Esc\n{screen}"));
    assert!(
        !screen.contains(CODEX_HOOKS_REVIEW)
            && screen.contains("OpenAI Codex")
            && !screen.contains("AH-EXITED"),
        "one Esc must close Codex's hooks review and leave Codex running; screen:\n{screen}\nlog: {}",
        log.path.display()
    );
    assert!(
        !screen.contains(OLD_ESC_PROMPT),
        "the recorder must not claim Esc; screen:\n{screen}"
    );
}

/// Claude Code's record of a user who has run it before and trusts `work`:
/// onboarding done, no login.
fn seed_trusting_claude_home(home: &Path, work: &Path) {
    let work = std::fs::canonicalize(work).expect("canonical work dir");
    let config = serde_json::json!({
        "numStartups": 3,
        "hasCompletedOnboarding": true,
        "lastOnboardingVersion": "2.1.300",
        "theme": "dark",
        "bypassPermissionsModeAccepted": true,
        "autoUpdates": false,
        "fullscreenUpsellSeenCount": 3,
        "fullscreenDownsellSeenCount": 5,
        "projects": { work.display().to_string(): { "hasTrustDialogAccepted": true } },
    });
    std::fs::write(home.join(".claude.json"), config.to_string()).expect("seed .claude.json");
}

/// A model endpoint that accepts every connection and never answers, so a
/// submitted turn stays in flight. The thread and its connections live until
/// the test process ends.
fn silent_endpoint() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the silent endpoint");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming().flatten() {
            held.push(stream);
        }
    });
    url
}

/// The text on Claude Code's input line (after its `❯` prompt), if shown.
fn claude_input_line(screen: &str) -> Option<String> {
    screen
        .lines()
        .rev()
        .find_map(|line| line.trim_start().strip_prefix('❯'))
        .map(|rest| rest.trim().to_string())
}

#[test]
fn real_claude_esc_interrupts_a_turn_and_double_esc_is_claudes() {
    let name = "real_claude_esc_interrupts_a_turn_and_double_esc_is_claudes";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let Some(claude) = agent_binary("AH_CLAUDE_BINARY", "claude") else {
        eprintln!("SKIP {name}: Claude Code is not installed (AH_CLAUDE_BINARY or claude on PATH)");
        return;
    };
    let mut log = TestLog::new(name);
    log.line(format!("claude: {}", claude.display()));
    let world = World::new();
    seed_trusting_claude_home(&world.home(), &world.work());
    let url = silent_endpoint();
    let script = world.launch_script(
        "claude",
        &["--home-isolation", "host", "--llm-api", &url],
        &["--dangerously-skip-permissions"],
        &[("AH_CLAUDE_BINARY", claude.display().to_string())],
    );
    let tmux = TmuxServer::start(world.root.path(), "turn", &script);
    tmux.wait_for(&mut log, "the composer", |screen| {
        screen.contains("bypass permissions on") || screen.contains("AH-EXITED")
    });
    std::thread::sleep(Duration::from_millis(1000));

    // A turn in flight: the endpoint never answers.
    tmux.type_text("uxfix turn");
    std::thread::sleep(Duration::from_millis(500));
    tmux.press_until(&mut log, "Enter submits the turn", "Enter", |screen| {
        screen.contains("esc to interrupt")
    });
    std::thread::sleep(Duration::from_millis(1000));

    // The first Esc of the session, pressed once, interrupts the turn and
    // gives the prompt back to the input line.
    tmux.keys(&["Escape"]);
    let deadline = Instant::now() + Duration::from_secs(15);
    let screen = loop {
        let screen = tmux.screen();
        if !screen.contains("esc to interrupt") || Instant::now() > deadline {
            break screen;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    log.line(format!("== after the first Esc\n{screen}"));
    assert!(
        !screen.contains("esc to interrupt") && !screen.contains("AH-EXITED"),
        "the first Esc must interrupt Claude Code's turn; screen:\n{screen}\nlog: {}",
        log.path.display()
    );
    assert!(
        !screen.contains(OLD_ESC_PROMPT),
        "the recorder must not claim Esc; screen:\n{screen}"
    );
    let screen = tmux.wait_for(&mut log, "the prompt is back on the input line", |screen| {
        claude_input_line(screen).as_deref() == Some("uxfix turn")
    });
    assert!(!screen.contains("AH-EXITED"));
    std::thread::sleep(AFTER_ESC);

    // Claude Code's own double Esc clears the input: both presses reach it
    // and the session stays.
    tmux.keys(&["Escape"]);
    std::thread::sleep(Duration::from_millis(300));
    tmux.keys(&["Escape"]);
    tmux.wait_for(
        &mut log,
        "a double Esc clears Claude Code's input",
        |screen| {
            claude_input_line(screen).is_some_and(|line| line.is_empty())
                || screen.contains("AH-EXITED")
        },
    );
    std::thread::sleep(AFTER_ESC);
    let screen = tmux.screen();
    log.line(format!("== after the double Esc\n{screen}"));
    assert!(
        !screen.contains("AH-EXITED") && !screen.contains(OLD_ESC_PROMPT),
        "a double Esc is Claude Code's and must not close the recorder; screen:\n{screen}\nlog: {}",
        log.path.display()
    );
    assert!(
        screen.contains(LEADER_CAPTION),
        "the status row names the leader (§6.0.5 LRK-AREQ5); screen:\n{screen}"
    );

    // Leader F10 closes the session and returns to the dashboard.
    tmux.keys(&[LEADER, "F10"]);
    tmux.wait_for(&mut log, "leader F10 closes the recorder", |screen| {
        screen.contains("AH-EXITED")
    });
}

// ---------------------------------------------------------------------------
// The leader key, the command palette and the mouse in the live recorder
// (`specs/ah-agent-record.md` §6.0.5, LRK-AREQ1..8)
// ---------------------------------------------------------------------------

/// [`BYTE_LOGGER`] that also enables mouse tracking (press/release, SGR), as
/// Claude Code does, before it reports ready.
const MOUSE_BYTE_LOGGER: &str = r#"#!/usr/bin/env bash
printf '\033[?2004h\033[?1000h\033[?1006h'
echo "BYTE-LOGGER READY"
stty raw -echo
while true; do
  b=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n')
  [ -n "$b" ] || break
  printf '%s ' "$b" >> "$UXFIX_BYTES"
  printf 'got %s\r\n' "$b"
done
"#;

/// A launch of the `--ah-lite` composition with the byte-logging stand-in
/// `agent_script` as Claude, in a private tmux server, waited until the
/// stand-in is ready. Returns the server and the stand-in's byte log.
fn launch_byte_logger(
    world: &World,
    log: &mut TestLog,
    label: &str,
    agent_script: &str,
) -> (TmuxServer, PathBuf) {
    let agent = world.root.path().join("byte-logger");
    std::fs::write(&agent, agent_script).expect("write stand-in");
    std::fs::set_permissions(&agent, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod stand-in");
    let bytes = world.root.path().join("bytes");
    std::fs::write(&bytes, "").expect("bytes file");
    let script = world.launch_script(
        "claude",
        HOST_HOME,
        &[],
        &[
            ("AH_CLAUDE_BINARY", agent.display().to_string()),
            ("UXFIX_BYTES", bytes.display().to_string()),
        ],
    );
    let tmux = TmuxServer::start(world.root.path(), label, &script);
    tmux.wait_for(log, "the stand-in is ready", |screen| {
        screen.contains("BYTE-LOGGER READY") || screen.contains("AH-EXITED")
    });
    assert!(
        !tmux.screen().contains("AH-EXITED"),
        "ah ended before any key; log: {}",
        log.path.display()
    );
    // Let the recorder draw its status row and process the stand-in's modes.
    std::thread::sleep(Duration::from_millis(800));
    (tmux, bytes)
}

/// LRK-AREQ1: a `?` typed in the middle of a prompt is the agent's. Before
/// §6.0.5 the live viewer took it as `keys:show-help` and opened Agent
/// Harbor's shortcut screen over the agent.
///
/// Stand-in, and why: the byte log shows exactly what reached the agent's PTY.
#[test]
fn recorder_question_mark_mid_prompt_reaches_the_agent() {
    let name = "recorder_question_mark_mid_prompt_reaches_the_agent";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let mut log = TestLog::new(name);
    let world = World::new();
    let (tmux, bytes) = launch_byte_logger(&world, &mut log, "qmark", BYTE_LOGGER);

    // The screen is read between `?` and `c`: the next key dismisses the help
    // of before §6.0.5, so it would be gone after `c`.
    tmux.keys(&["a", "b", "?"]);
    wait_for_bytes(&bytes, &mut log, "a b ?", "61 62 3f ");
    std::thread::sleep(Duration::from_millis(800));
    let screen = tmux.screen();
    log.line(format!("== after a b ?\n{screen}"));
    assert!(
        !screen.contains("Keyboard Shortcuts"),
        "a bare ? must not open Agent Harbor's shortcut help (LRK-AREQ1); screen:\n{screen}\nlog: {}",
        log.path.display()
    );
    tmux.keys(&["c"]);
    wait_for_bytes(&bytes, &mut log, "a b ? c", "61 62 3f 63 ");
    tmux.keys(&[LEADER, "F10"]);
    tmux.wait_for(&mut log, "leader F10 closes the recorder", |screen| {
        screen.contains("AH-EXITED")
    });
}

/// A stand-in agent that logs the pieces its input arrives in: every read(2)
/// of its terminal is one line of `$UXFIX_BYTES`, the bytes it returned as
/// two hex digits each. `dd count=1` is exactly one read.
const READ_LOGGER: &str = r#"#!/usr/bin/env bash
printf '\033[?2004h'
echo "BYTE-LOGGER READY"
stty raw -echo
while true; do
  r=$(dd bs=65536 count=1 2>/dev/null | od -An -v -tx1 | tr -d ' \n')
  [ -n "$r" ] || break
  printf '%s\n' "$r" >> "$UXFIX_BYTES"
done
"#;

/// The note the fleet's `fleet-campaign send` types into a manager's pane:
/// several lines, about 1.4 KiB, typed with `tmux send-keys -l`.
fn typed_note() -> String {
    let line = "Operator note: continue with the trial; file the daemon issue first, \
                then reproduce it as a scenario before you change any code.";
    (1..=10).map(|n| format!("{n}. {line}")).collect::<Vec<_>>().join("\n")
}

/// `specs/ah-agent-record.md` §4.1 "Input keeps the pieces the terminal
/// sent": a note typed in one burst reaches the agent's PTY in one write, and
/// the Enter pressed 0.3 s later is a read of its own.
///
/// The fleet's `fleet-campaign send` types a note with `tmux send-keys -l`
/// and presses Enter 0.3 s later. tmux hands the whole note to the pane in
/// one piece, and a terminal running Claude Code directly gives it one read
/// for the note and one for the Enter. The recorder wrote one PTY write per
/// key: the agent read the note in hundreds of pieces, and an agent busy
/// redrawing after each piece read the Enter together with the note's tail.
/// Claude Code takes a multi-character read holding a carriage return for a
/// paste, so the note stayed in its composer with a line break added
/// (main-manager, 2026-11-06, a 16-hour session whose note took 14 s to
/// arrive). The test fails on that per-key relay: the note arrives in many
/// reads, or the Enter shares a read with text.
///
/// The stand-in reads promptly, so this pins the recorder's writes, not a
/// slow agent's reads: an agent that has not read the note before the Enter
/// is queued gets both in one read, with or without the recorder.
///
/// Stand-in, and why: only a program that logs each read(2) shows how the
/// recorder chunked its writes; no real TUI exposes that.
#[test]
fn recorder_forwards_a_typed_burst_in_one_write() {
    let name = "recorder_forwards_a_typed_burst_in_one_write";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let mut log = TestLog::new(name);
    let world = World::new();
    let (tmux, reads) = launch_byte_logger(&world, &mut log, "burst", READ_LOGGER);

    let note = typed_note();
    // Typed `\n` reaches the agent as LF (Ctrl+J), each other key as itself.
    let note_hex: String = note.bytes().map(|b| format!("{b:02x}")).collect();
    tmux.type_text(&note);
    std::thread::sleep(Duration::from_millis(300));
    tmux.keys(&["Enter"]);

    let expected = format!("{note_hex}0d");
    let deadline = Instant::now() + Duration::from_secs(15);
    let pieces: Vec<String> = loop {
        let pieces: Vec<String> = read_bytes(&reads).lines().map(str::to_owned).collect();
        if pieces.concat() == expected || Instant::now() > deadline {
            break pieces;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    log.line(format!(
        "{} reads, sizes {:?}",
        pieces.len(),
        pieces.iter().map(|piece| piece.len() / 2).collect::<Vec<_>>()
    ));
    assert_eq!(
        pieces.concat(),
        expected,
        "the agent must receive the typed note and then Enter, in order; log: {}",
        log.path.display()
    );
    assert_eq!(
        pieces.last().map(String::as_str),
        Some("0d"),
        "the Enter pressed 0.3 s after the note must be a read of its own, not part of \
         the note's tail ({} reads); log: {}",
        pieces.len(),
        log.path.display()
    );
    // One write for the burst. The terminal reader may hand it over in a few
    // parts (its read buffer is smaller than the note), never key by key.
    assert!(
        pieces.len() <= 4,
        "the typed note must reach the agent in one piece, not key by key: {} reads; log: {}",
        pieces.len(),
        log.path.display()
    );

    tmux.keys(&[LEADER, "F10"]);
    tmux.wait_for(&mut log, "leader F10 closes the recorder", |screen| {
        screen.contains("AH-EXITED")
    });
}

/// LRK-AREQ1/3/4/5/6 in the real terminal: a bare F4 is written to the agent
/// and switches nothing; the status row names the leader; leader ? opens the
/// command palette, `activity` + Enter runs the view toggle (the Agent
/// Activity view shows); leader F4 returns; leader leader writes one 0x1E;
/// leader F10 closes the session. The operator's build (fleet 0.6.16,
/// agent-harbor 4ee2688b) dropped a bare F4 (`resolves_key` claimed it and
/// `record.rs` neither wrote nor acted on it); 6075d0b5a made it toggle.
///
/// Stand-in, and why: the byte log shows exactly which keys reached the
/// agent's PTY; the views are the recorder's.
#[test]
fn recorder_leader_palette_switches_views_and_bare_f4_is_the_agents() {
    let name = "recorder_leader_palette_switches_views_and_bare_f4_is_the_agents";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let mut log = TestLog::new(name);
    let world = World::new();
    let (tmux, bytes) = launch_byte_logger(&world, &mut log, "leader", BYTE_LOGGER);

    // A bare F4 is the agent's (tmux sends ESC O S; the recorder re-encodes
    // F4 as ESC [ 1 4 ~), and the agent's terminal stays shown.
    tmux.keys(&["F4"]);
    let deadline = Instant::now() + Duration::from_secs(15);
    let got = loop {
        let got = read_bytes(&bytes);
        if got.contains("1b 5b 31 34 7e ") || got.contains("1b 4f 53 ") {
            break got;
        }
        if Instant::now() > deadline {
            let screen = tmux.screen();
            log.line(format!("bare F4: MISSING in {got:?}\n{screen}"));
            panic!(
                "a bare F4 must be written to the agent (LRK-AREQ1/6); it received {got:?}; \
                 screen:\n{screen}\nlog: {}",
                log.path.display()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    log.line(format!("bare F4: ok ({got})"));
    let screen = tmux.screen();
    assert!(
        !screen.contains("Switch to Claude TUI"),
        "a bare F4 must not switch views; screen:\n{screen}\nlog: {}",
        log.path.display()
    );
    let screen = tmux.wait_for(&mut log, "the status row names the leader", |screen| {
        screen.contains(LEADER_CAPTION)
    });
    assert!(
        !screen.contains("F4 Switch to AH TUI") && !screen.contains("F10 Close session"),
        "the bare-key hints are gone (LRK-AREQ5); screen:\n{screen}"
    );

    // Leader ? opens the command palette, listing the toggle with its keys.
    let before = read_bytes(&bytes);
    tmux.press_keys_until(
        &mut log,
        "leader ? opens the palette",
        &[LEADER, "?"],
        |screen| screen.contains("Ctrl+6 Tab"),
    );
    // The toggle is named "Switch between the agent's TUI and the AH TUI"
    // (its operation's description, as the `?` help names it, LRK-AREQ4); no
    // other command's name holds "between".
    tmux.type_text("between");
    tmux.wait_for(&mut log, "the palette narrows to the toggle", |screen| {
        screen.contains("\u{203a} between")
            && screen.contains("Ctrl+6 Tab")
            && !screen.contains("Ctrl+6 F10")
    });
    tmux.keys(&["Enter"]);
    tmux.wait_for(&mut log, "Enter runs the toggle", |screen| {
        screen.contains("Switch to Claude TUI")
    });
    assert_eq!(
        read_bytes(&bytes),
        before,
        "nothing typed into the palette reaches the agent (LRK-AREQ4); log: {}",
        log.path.display()
    );

    // Leader F4 returns to the agent's terminal.
    tmux.press_keys_until(
        &mut log,
        "leader F4 returns to the agent's terminal",
        &[LEADER, "F4"],
        |screen| screen.contains(LEADER_CAPTION) && !screen.contains("Switch to Claude TUI"),
    );
    assert_eq!(read_bytes(&bytes), before, "leader F4 is not the agent's");

    // Leader leader writes one leader.
    tmux.keys(&[LEADER, LEADER]);
    wait_for_bytes(&bytes, &mut log, "leader leader", &format!("{before}1e "));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        read_bytes(&bytes),
        format!("{before}1e "),
        "exactly one 0x1E"
    );

    let before = read_bytes(&bytes);
    tmux.keys(&[LEADER, "F10"]);
    tmux.wait_for(&mut log, "leader F10 closes the recorder", |screen| {
        screen.contains("AH-EXITED")
    });
    assert_eq!(read_bytes(&bytes), before, "leader F10 is not the agent's");
}

/// A tmux client attached to the private server from a pseudo-terminal this
/// test owns, so the test can type into the client's input what a terminal
/// emulator sends for a mouse event: tmux then handles it as a real one
/// (`mouse on`: copy mode, or forwarding to a pane that tracks the mouse).
/// `tmux send-keys` cannot synthesize a wheel event.
struct AttachedClient {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    writer: Box<dyn std::io::Write + Send>,
}

impl AttachedClient {
    fn attach(tmux_dir: &Path, socket: &str, log: &mut TestLog) -> Self {
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 41,
                cols: 140,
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
        // Keep the master alive as long as the reader and writer are.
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
                log.path.display()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(800));
        log.line("client attached");
        Self { child, writer }
    }

    /// Type raw bytes into the client, as its terminal emulator would.
    fn send(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).expect("write to the tmux client");
        self.writer.flush().expect("flush the tmux client");
    }
}

impl Drop for AttachedClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn pane_format(tmux: &TmuxServer, format: &str) -> String {
    let output = tmux
        .command()
        .args(["display-message", "-p", "-t", "t", format])
        .reliable_output()
        .expect("tmux display-message");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// An SGR wheel-up at client cell (10, 5), well inside the pane.
const WHEEL_UP: &[u8] = b"\x1b[<64;10;5M";

/// LRK-AREQ8: the recorder mirrors the agent's mouse tracking onto its pane,
/// so under tmux with `mouse on` a wheel event reaches the agent (in SGR,
/// buttons 64/65) and tmux does not enter copy mode. Before §6.0.5 the live
/// recorder enabled no mouse mode: the wheel started tmux's copy mode and
/// Claude Code, which scrolls its own UI on wheel events, never saw it.
///
/// Stand-in, and why: the byte log shows exactly what reached the agent's
/// PTY. tmux and its mouse handling are real; the wheel event is typed into
/// a real tmux client's terminal.
#[test]
fn recorder_forwards_wheel_to_a_mouse_tracking_agent() {
    let name = "recorder_forwards_wheel_to_a_mouse_tracking_agent";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let mut log = TestLog::new(name);
    let world = World::new();
    let (tmux, bytes) = launch_byte_logger(&world, &mut log, "wheel", MOUSE_BYTE_LOGGER);
    let status = tmux.command().args(["set", "-g", "mouse", "on"]).status().expect("tmux set");
    assert!(status.success(), "tmux set -g mouse on");
    let mut client =
        AttachedClient::attach(&world.root.path().join("tmux"), tmux.socket(), &mut log);

    let flags = pane_format(&tmux, "#{mouse_any_flag} #{mouse_sgr_flag}");
    log.line(format!("pane mouse flags (any sgr): {flags}"));
    client.send(WHEEL_UP);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !read_bytes(&bytes).contains("1b 5b 3c 36 34 3b ") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let got = read_bytes(&bytes);
    let in_mode = pane_format(&tmux, "#{pane_in_mode}");
    log.line(format!(
        "after the wheel: bytes {got:?}, pane_in_mode {in_mode}\n{}",
        tmux.screen()
    ));
    assert!(
        got.contains("1b 5b 3c 36 34 3b "),
        "the wheel must reach the mouse-tracking agent as SGR button 64 (LRK-AREQ8); it \
         received {got:?}; the recorder's pane tracks (any sgr) = {flags}, pane_in_mode = \
         {in_mode}; log: {}",
        log.path.display()
    );
    assert_eq!(
        in_mode,
        "0",
        "tmux must not enter copy mode on a wheel event the agent takes; log: {}",
        log.path.display()
    );
    drop(client);
    tmux.keys(&[LEADER, "F10"]);
    tmux.wait_for(&mut log, "leader F10 closes the recorder", |screen| {
        screen.contains("AH-EXITED")
    });
}

/// LRK-AREQ8, control case: an agent that tracks no mouse mode leaves the
/// wheel to the outer terminal. The recorder enables none, so tmux enters
/// copy mode and nothing reaches the agent. This holds before §6.0.5 too; it
/// proves the harness types a real wheel event that tmux acts on.
#[test]
fn recorder_leaves_wheel_to_tmux_when_the_agent_tracks_no_mouse() {
    let name = "recorder_leaves_wheel_to_tmux_when_the_agent_tracks_no_mouse";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let mut log = TestLog::new(name);
    let world = World::new();
    let (tmux, bytes) = launch_byte_logger(&world, &mut log, "nowheel", BYTE_LOGGER);
    let status = tmux.command().args(["set", "-g", "mouse", "on"]).status().expect("tmux set");
    assert!(status.success(), "tmux set -g mouse on");
    let mut client =
        AttachedClient::attach(&world.root.path().join("tmux"), tmux.socket(), &mut log);

    let flags = pane_format(&tmux, "#{mouse_any_flag}");
    assert_eq!(
        flags,
        "0",
        "the recorder must not track the mouse for an agent that does not; log: {}",
        log.path.display()
    );
    assert_eq!(
        pane_format(&tmux, "#{pane_in_mode}"),
        "0",
        "not in copy mode yet"
    );
    client.send(WHEEL_UP);
    let deadline = Instant::now() + Duration::from_secs(10);
    while pane_format(&tmux, "#{pane_in_mode}") != "1" {
        assert!(
            Instant::now() < deadline,
            "the wheel must put tmux in copy mode; log: {}",
            log.path.display()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        read_bytes(&bytes),
        "",
        "nothing reaches an agent that tracks no mouse; log: {}",
        log.path.display()
    );
    // Leave copy mode, then close the session.
    tmux.keys(&["-X", "cancel"]);
    drop(client);
    tmux.keys(&[LEADER, "F10"]);
    tmux.wait_for(&mut log, "leader F10 closes the recorder", |screen| {
        screen.contains("AH-EXITED")
    });
}

/// A stand-in agent that keeps its terminal cursor where an inline TUI keeps
/// it (`specs/ah-agent-record.md` §6.0.6): it draws a prompt box, parks the
/// cursor after `> ` with CUP in a steady underline (DECSCUSR 4), echoes
/// typed letters and moves the cursor after them. `Ctrl-O` writes a status
/// line far from the prompt and returns the cursor, `Ctrl-T` hides the
/// cursor and `Ctrl-Y` shows it, `Ctrl-U` selects a blinking block, and
/// `Ctrl-W` writes `日本 x` on row 16 (two wide characters) with the cursor
/// after it.
const CURSOR_AGENT: &str = r#"#!/usr/bin/env bash
stty raw -echo
printf '\033[4 q\033[2J\033[HCURSOR-AGENT READY'
printf '\033[10;1H+--------------------------------------+'
printf '\033[11;1H|\033[11;40H|\033[12;1H+--------------------------------------+'
printf '\033[11;3H> '
row=11; col=5; n=0
printf '\033[%d;%dH' $row $col
while IFS= read -r -s -n1 -d '' ch; do
  case "$ch" in
    $'\x0f') n=$((n+1)); printf '\033[4;1Hstatus line %d with a long tail of text\033[K\033[%d;%dH' $n $row $col ;;
    $'\x14') printf '\033[?25l' ;;
    $'\x19') printf '\033[?25h' ;;
    $'\x15') printf '\033[1 q' ;;
    $'\x17') row=16; col=7; printf '\033[16;1H日本 x\033[16;7H' ;;
    [a-z]) printf '%s' "$ch"; col=$((col+1)); printf '\033[%d;%dH' $row $col ;;
  esac
done
"#;

/// The pane's cursor as tmux keeps it: (x, y, shown, shape, blinking).
fn pane_cursor(tmux: &TmuxServer) -> (u16, u16, bool, String, bool) {
    let report = pane_format(
        tmux,
        "#{cursor_x} #{cursor_y} #{cursor_flag} #{cursor_shape} #{cursor_blinking}",
    );
    let fields: Vec<&str> = report.split(' ').collect();
    assert_eq!(fields.len(), 5, "tmux cursor report {report:?}");
    (
        fields[0].parse().expect("cursor_x"),
        fields[1].parse().expect("cursor_y"),
        fields[2] == "1",
        fields[3].to_string(),
        fields[4] == "1",
    )
}

/// Wait until the pane's cursor satisfies `done`; panics with the last
/// report and the screen otherwise.
fn wait_for_cursor(
    tmux: &TmuxServer,
    log: &mut TestLog,
    what: &str,
    done: impl Fn(&(u16, u16, bool, String, bool)) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let cursor = pane_cursor(tmux);
        if done(&cursor) {
            log.line(format!("== {what}: ok {cursor:?}"));
            return;
        }
        if Instant::now() > deadline {
            let screen = tmux.screen();
            log.line(format!("== {what}: FAILED {cursor:?}\n{screen}"));
            panic!(
                "{what}: the pane's cursor is {cursor:?}; screen:\n{screen}\nlog: {}",
                log.path.display()
            );
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Finding E (2026-11-03): the recorder's terminal cursor is the agent's
/// (`specs/ah-agent-record.md` §6.0.6): at the agent's cursor cell as it
/// types and writes elsewhere, in the agent's shape, at the agent's cell
/// while hidden (where an input method and a screen reader look for it),
/// at the command palette's search while that is open and back at the
/// agent's input after it closes; and the text after a wide character stays
/// in the agent's columns. The agent's terminal is drawn from the pane's
/// top-left corner, so the agent's 1-based (row, col) is the pane's
/// 0-based (col - 1, row - 1). Before the fix the shape was always a steady
/// bar, a hidden cursor stayed where the frame's drawing left it, the
/// palette left the cursor at the agent's prompt under it, and every wide
/// character was followed by a blank column.
#[test]
fn recorder_mirrors_the_agents_cursor() {
    let name = "recorder_mirrors_the_agents_cursor";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    let mut log = TestLog::new(name);
    let world = World::new();
    let agent = world.root.path().join("cursor-agent");
    std::fs::write(&agent, CURSOR_AGENT).expect("write stand-in");
    std::fs::set_permissions(&agent, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod stand-in");
    let sockets = world.runtime.path().join("sockets");
    std::fs::create_dir_all(&sockets).expect("socket dir");
    let script = world.launch_script(
        "claude",
        HOST_HOME,
        &[],
        &[
            ("AH_CLAUDE_BINARY", agent.display().to_string()),
            ("AH_SOCKET_DIR", sockets.display().to_string()),
            (
                "XDG_CACHE_HOME",
                world.root.path().join("cache").display().to_string(),
            ),
            (
                "AH_LOG_FILE",
                world.root.path().join("ah.log").display().to_string(),
            ),
        ],
    );
    let tmux = TmuxServer::start(world.root.path(), "cursor", &script);
    tmux.wait_for(&mut log, "the stand-in is ready", |screen| {
        screen.contains("CURSOR-AGENT READY") || screen.contains("AH-EXITED")
    });
    assert!(
        !tmux.screen().contains("AH-EXITED"),
        "ah ended before any key"
    );

    wait_for_cursor(
        &tmux,
        &mut log,
        "after the prompt, in the agent's shape",
        |c| (c.0, c.1, c.2, c.3.as_str(), c.4) == (4, 10, true, "underline", false),
    );
    tmux.type_text("abc");
    wait_for_cursor(&tmux, &mut log, "after the typed text", |c| {
        (c.0, c.1, c.2) == (7, 10, true)
    });
    tmux.keys(&["C-o"]);
    tmux.wait_for(&mut log, "the status line", |screen| {
        screen.contains("status line 1 with")
    });
    wait_for_cursor(
        &tmux,
        &mut log,
        "back at the input after the status line",
        |c| (c.0, c.1, c.2) == (7, 10, true),
    );

    // Hidden: not shown, and still at the agent's cell after the agent wrote
    // elsewhere (the frame drew the status line last).
    tmux.keys(&["C-t"]);
    wait_for_cursor(&tmux, &mut log, "hidden", |c| !c.2);
    tmux.keys(&["C-o"]);
    tmux.wait_for(&mut log, "the second status line", |screen| {
        screen.contains("status line 2 with")
    });
    wait_for_cursor(&tmux, &mut log, "hidden, at the agent's cell", |c| {
        (c.0, c.1, c.2) == (7, 10, false)
    });
    tmux.keys(&["C-y"]);
    wait_for_cursor(&tmux, &mut log, "shown again", |c| {
        (c.0, c.1, c.2) == (7, 10, true)
    });
    tmux.keys(&["C-u"]);
    wait_for_cursor(&tmux, &mut log, "a blinking block", |c| {
        (c.3.as_str(), c.4) == ("block", true)
    });

    // The command palette owns the cursor: after its search text.
    tmux.keys(&[LEADER, "?"]);
    let screen = tmux.wait_for(&mut log, "the palette", |screen| {
        screen.contains("Agent Harbor commands")
    });
    let (search_row, search_col) = screen
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            line.chars().position(|c| c == '\u{203a}').map(|col| (row as u16, col as u16))
        })
        .expect("the palette's search prompt");
    wait_for_cursor(&tmux, &mut log, "at the palette's search", |c| {
        (c.0, c.1, c.2) == (search_col + 2, search_row, true)
    });
    tmux.keys(&["Escape"]);
    tmux.wait_for(&mut log, "the palette closes", |screen| {
        !screen.contains("Agent Harbor commands")
    });
    wait_for_cursor(&tmux, &mut log, "back at the agent's input", |c| {
        (c.0, c.1, c.2, c.3.as_str()) == (7, 10, true, "block")
    });

    // Wide characters: the text after them stays in the agent's columns.
    tmux.keys(&["C-w"]);
    let screen = tmux.wait_for(&mut log, "the wide characters", |screen| {
        screen.lines().nth(15).is_some_and(|line| line.contains('x'))
    });
    let row = screen.lines().nth(15).unwrap_or_default().trim_end().to_string();
    assert_eq!(
        row,
        "日本 x",
        "a wide character is followed by no blank column; log: {}",
        log.path.display()
    );
    wait_for_cursor(&tmux, &mut log, "right after the wide text", |c| {
        (c.0, c.1, c.2) == (6, 15, true)
    });

    tmux.keys(&[LEADER, "F10"]);
    tmux.wait_for(&mut log, "leader F10 closes the recorder", |screen| {
        screen.contains("AH-EXITED")
    });
}

/// A stand-in agent that uses `ssh` from inside the session: it downloads
/// `$SSH_PAYLOAD` from the private server and compares it, then opens an
/// interactive `ssh -tt` the test types into. `ah` first runs it as
/// `--version`, which it answers at once (no version, as a probe that timed
/// out). It records in `$SSH_LOG.shim` whether its recorder socket is live
/// and its `LD_PRELOAD`, in a file because the screen is cleared when a
/// session ends: without the shim under test and a live recorder the test
/// would prove nothing.
const SSH_AGENT: &str = r#"#!/usr/bin/env bash
[ "$1" = --version ] && exit 0
if [[ -S "$AH_CMDTRACE_SOCKET" ]]; then
  printf 'RECORDER-LIVE\n%s\n' "$LD_PRELOAD" > "$SSH_LOG.shim"
else
  printf 'RECORDER-ABSENT %s\n%s\n' "$AH_CMDTRACE_SOCKET" "$LD_PRELOAD" > "$SSH_LOG.shim"
fi
if ssh -F "$SSH_CONFIG" t "cat '$SSH_PAYLOAD'" 2>"$SSH_LOG" | cmp -s - "$SSH_PAYLOAD"; then
  echo "SSH-DOWNLOAD intact"
else
  echo "SSH-DOWNLOAD corrupted"
fi
echo "SSH-AGENT READY"
ssh -tt -F "$SSH_CONFIG" t "exec bash --norc --noprofile -i" 2>>"$SSH_LOG"
printf 'SSH-TT-EXITED %s\n' "$?"
sleep 600
"#;

/// `ssh` run by an agent under the live recorder (the `--ah-lite`
/// composition, with the command-trace shim preloaded and its recorder
/// socket live) moves bytes intact, and an interactive `ssh -tt` takes typed
/// input and exits cleanly. The 0.6.16 shim wrote its trace frames into
/// ssh's TCP connection, which ssh had reclaimed descriptor 3 for: the
/// download came back corrupted and the interactive session was dropped at
/// its first output (`specs/Command-Execution-Tracing.md` § "2. Fail-Open
/// Connection Strategy"; fixed by 788872cd6a). The only command-trace shim
/// in the agent's preload must be the one under test: a shim inherited from
/// an `ah` session the test runs in would be loaded into `ssh` as well.
///
/// Stand-in, and why: the agent is a script so it can run `ssh` itself; the
/// recorder, the shim, `ssh`, `sshd` and the terminal are real. The server
/// is private (its own keys, a free loopback port) and killed with the test.
#[test]
fn ssh_from_a_recorded_session_is_intact() {
    let name = "ssh_from_a_recorded_session_is_intact";
    if !tmux_available() {
        eprintln!("SKIP {name}: tmux is not installed");
        return;
    }
    if let Some(missing) = private_sshd::OPENSSH_BINARIES
        .iter()
        .find(|binary| private_sshd::find_on_path(binary).is_none())
    {
        eprintln!("SKIP {name}: {missing} is not installed");
        return;
    }
    let mut log = TestLog::new(name);
    let world = World::new();
    let sshd_dir = world.root.path().join("sshd");
    std::fs::create_dir_all(&sshd_dir).expect("sshd dir");
    let sshd = private_sshd::PrivateSshd::start(&sshd_dir);
    // 2 MB that no transport would produce by accident.
    let payload: Vec<u8> =
        (0u32..2_000_000).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    let payload_path = world.root.path().join("payload");
    std::fs::write(&payload_path, &payload).expect("write payload");
    let ssh_log = world.root.path().join("ssh.log");

    let agent = world.root.path().join("ssh-agent");
    std::fs::write(&agent, SSH_AGENT).expect("write stand-in");
    std::fs::set_permissions(&agent, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod stand-in");
    let script = world.launch_script(
        "claude",
        HOST_HOME,
        &[],
        &[
            ("AH_CLAUDE_BINARY", agent.display().to_string()),
            ("SSH_CONFIG", sshd.client_config.display().to_string()),
            ("SSH_PAYLOAD", payload_path.display().to_string()),
            ("SSH_LOG", ssh_log.display().to_string()),
        ],
    );
    let tmux = TmuxServer::start(world.root.path(), "ssh", &script);
    let screen = tmux.wait_for(&mut log, "the stand-in's download", |screen| {
        screen.contains("SSH-AGENT READY") || screen.contains("AH-EXITED")
    });
    let ssh_stderr = || std::fs::read_to_string(&ssh_log).unwrap_or_default();
    let shim_report =
        std::fs::read_to_string(ssh_log.with_extension("log.shim")).unwrap_or_default();
    let mut report = shim_report.lines();
    let recorder = report.next().unwrap_or_default();
    let preloaded_shims: Vec<&str> = report
        .next()
        .unwrap_or_default()
        .split([':', ' '])
        .filter(|entry| entry.contains("ah_command_trace_shim"))
        .collect();
    let shim_under_test = command_trace_shim()
        .expect("the command-trace shim, built")
        .display()
        .to_string();
    assert!(
        recorder == "RECORDER-LIVE"
            && !preloaded_shims.is_empty()
            && preloaded_shims.iter().all(|shim| *shim == shim_under_test),
        "the stand-in agent must run under the command-trace shim under test and no other \
         ({shim_under_test}) with a live recorder socket: {shim_report:?}; \
         screen:\n{screen}\nlog: {}",
        log.path.display()
    );
    assert!(
        screen.contains("SSH-DOWNLOAD intact"),
        "ssh's download from inside the recorded session was not intact; screen:\n{screen}\n\
         ssh stderr: {}\nlog: {}",
        ssh_stderr(),
        log.path.display()
    );

    // The remote shell is up once its prompt (`bash --norc`'s default,
    // `bash-<version>$ `) has been drawn; type into it.
    let screen = tmux.wait_for(&mut log, "the remote shell's prompt", |screen| {
        screen.contains("bash-") || screen.contains("SSH-TT-EXITED")
    });
    assert!(
        !screen.contains("SSH-TT-EXITED"),
        "the interactive ssh session ended before its prompt; screen:\n{screen}\n\
         ssh stderr: {}\nlog: {}",
        ssh_stderr(),
        log.path.display()
    );
    tmux.type_text("echo typed-$((6*7))");
    tmux.keys(&["Enter"]);
    let screen = tmux.wait_for(&mut log, "the remote shell's answer", |screen| {
        screen.contains("typed-42") || screen.contains("SSH-TT-EXITED")
    });
    assert!(
        screen.contains("typed-42") && !screen.contains("SSH-TT-EXITED"),
        "the interactive ssh session did not answer typed input; screen:\n{screen}\n\
         ssh stderr: {}\nlog: {}",
        ssh_stderr(),
        log.path.display()
    );
    tmux.type_text("exit");
    tmux.keys(&["Enter"]);
    let screen = tmux.wait_for(&mut log, "the interactive ssh's exit", |screen| {
        screen.contains("SSH-TT-EXITED")
    });
    assert!(
        screen.contains("SSH-TT-EXITED 0"),
        "the interactive ssh session did not exit cleanly; screen:\n{screen}\n\
         ssh stderr: {}\nlog: {}",
        ssh_stderr(),
        log.path.display()
    );
}
