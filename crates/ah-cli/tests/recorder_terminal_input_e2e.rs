// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! Keys typed into the terminal of an `ah <agent> --no-sandbox --working-copy
//! in-place --fs-snapshots disable --home-isolation host` launch reach the
//! agent: the composition the fleet's `ai --ah-lite --no-tmux <agent>` runs
//! (FC4 UXFIX, HL15 and HL7 of
//! `milestones/2026-10-16-Host-Home-Launch-Composition.milestones.org`).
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
//!   paste) receives Enter and C-m as CR, Down, a single Esc, Ctrl-C and a
//!   bracketed multi-line paste; a single Esc does not end the session and a
//!   double Esc does.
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
//!
//! The real-TUI tests need the binaries (`AH_CLAUDE_BINARY` /
//! `AH_CODEX_BINARY`, else `claude` / `codex` on `PATH`) and skip with a
//! message naming the missing one. They never log in: HOME (and
//! `_AH_TEST_HOME`, `AH_HOME`, `XDG_RUNTIME_DIR`) are temporary directories
//! with no real credential; Claude Code gets an onboarding-complete
//! `.claude.json` and no login, Codex a dummy API key in its `auth.json`. No
//! prompt is ever submitted, so no model request is made; the placeholder
//! test's endpoint is a local listener. Every test needs `tmux` and skips
//! without it.

use std::{
    io::Write as _,
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const SCREEN_TIMEOUT: Duration = Duration::from_secs(60);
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

/// A private tmux server: its own socket name and `TMUX_TMPDIR`, no
/// configuration, killed on drop.
struct TmuxServer {
    socket: String,
    tmpdir: PathBuf,
}

impl TmuxServer {
    fn command(&self) -> Command {
        let mut command = Command::new("tmux");
        command
            .env("TMUX_TMPDIR", &self.tmpdir)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .args(["-L", &self.socket, "-f", "/dev/null"]);
        command
    }

    fn start(root: &Path, label: &str, shell_command: &str) -> Self {
        let tmpdir = root.join("tmux");
        std::fs::create_dir_all(&tmpdir).expect("tmux dir");
        let server = Self {
            socket: format!("ahux-{label}-{}", std::process::id()),
            tmpdir,
        };
        let status = server
            .command()
            .args(["new-session", "-d", "-s", "t", "-x", "140", "-y", "40"])
            .arg(shell_command)
            .status()
            .expect("run tmux new-session");
        assert!(status.success(), "start the private tmux server");
        server
    }

    fn screen(&self) -> String {
        let output = self
            .command()
            .args(["capture-pane", "-p", "-t", "t"])
            .output()
            .expect("tmux capture-pane");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn keys(&self, keys: &[&str]) {
        let status = self
            .command()
            .args(["send-keys", "-t", "t"])
            .args(keys)
            .status()
            .expect("tmux send-keys");
        assert!(status.success(), "tmux send-keys {keys:?}");
    }

    fn type_text(&self, text: &str) {
        let status = self
            .command()
            .args(["send-keys", "-t", "t", "-l", text])
            .status()
            .expect("tmux send-keys -l");
        assert!(status.success(), "tmux send-keys -l");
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
        std::thread::sleep(Duration::from_millis(800));
        for attempt in 1..=3 {
            self.keys(&[key]);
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

impl Drop for TmuxServer {
    fn drop(&mut self) {
        let _ = self.command().arg("kill-server").status();
    }
}

fn tmux_available() -> bool {
    Command::new("tmux")
        .arg("-V")
        .output()
        .is_ok_and(|output| output.status.success())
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
        if let Some(proxy) = ah_test_paths::find_executable("llm-api-proxy") {
            vars.push(("AH_LLM_API_PROXY_BIN".into(), proxy.display().to_string()));
        }
        if let Some(shim) = ah_test_paths::find_shared_library("ah_command_trace_shim") {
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
        script
            .push_str("for v in $(compgen -e | grep -E '^CLAUDE_CODE_'); do unset \"$v\"; done\n");
        for (key, value) in &vars {
            script.push_str(&format!("export {key}={}\n", quote(value)));
        }
        let mut command = vec![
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
        script.push_str("echo \"AH-EXITED $?\"\nsleep 600\n");
        let path = self.root.path().join("launch.sh");
        std::fs::write(&path, script).expect("write launch script");
        format!("bash {}", quote(&path.display().to_string()))
    }
}

/// The `--ah-lite` composition's isolation flag, for the caller's HOME.
const HOST_HOME: &[&str] = &["--home-isolation", "host"];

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
    expect(&mut log, "Down", &|| tmux.keys(&["Down"]), "1b 5b 42 ");
    expect(&mut log, "Enter", &|| tmux.keys(&["Enter"]), "1b 5b 42 0d ");
    expect(&mut log, "C-m", &|| tmux.keys(&["C-m"]), "1b 5b 42 0d 0d ");
    expect(&mut log, "Esc", &|| tmux.keys(&["Escape"]), "0d 0d 1b ");
    std::thread::sleep(AFTER_ESC);
    expect(&mut log, "Ctrl-C", &|| tmux.keys(&["C-c"]), "0d 0d 1b 03 ");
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

    // One Esc never ends the session; two within the confirmation window do.
    assert!(
        !tmux.screen().contains("AH-EXITED"),
        "a single Esc ended the session"
    );
    tmux.keys(&["Escape"]);
    std::thread::sleep(Duration::from_millis(300));
    tmux.keys(&["Escape"]);
    tmux.wait_for(&mut log, "a double Esc closes the recorder", |screen| {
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
