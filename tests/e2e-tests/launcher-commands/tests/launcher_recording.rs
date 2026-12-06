// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session recording verification tests for direct launcher commands.
//!
//! Most of these tests verify that launcher commands have the correct
//! interface for being wrapped by `ah agent record`: correct flags, clean exit
//! behavior, and that all expected launcher subcommands exist.
//!
//! `launcher_muse_basic_scenario` (Muse campaign M4) runs the whole recorded
//! launch: the real `ah` binary runs the REAL `muse` binary (Muse Code). The
//! only stand-in is the LLM — the scenario test server (`llm-api-proxy
//! test-server --agent-type muse`) reached through `--llm-api` — because
//! Muse's real endpoint (`api.meta.ai`) needs a Meta account, and only model
//! output (a scripted tool call and reply) is needed. The key is invented;
//! Muse runs in Agent Harbor's managed home under a temporary `AH_HOME`; every
//! proxy variable points at a local tripwire so a request that tries to leave
//! for anywhere but the mock fails the test.
//!
//! `launcher_zcode_basic_scenario` (ZCode campaign M6) does the same for the
//! REAL `zcode` CLI through `ah zcode`: the scenario test server stands in for
//! the model behind an Anthropic Messages endpoint and ZCode runs in Agent
//! Harbor's managed home.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use launcher_commands_e2e::{
    PrivateDaemonStop, ProxyHandle, apply_env, private_daemon_env, resolve_ah_bin,
    resolve_scenario_file,
};

/// Verify that `ah codex` exposes the flags needed for record wrapping.
///
/// When `ah agent record` wraps a launcher command, it needs the command to
/// support `--non-interactive`, `--no-sandbox`, `--cwd`, and `--llm-api`
/// flags. This test confirms they appear in the help output.
#[test]
fn test_codex_wrappable_by_record() {
    let ah_bin = resolve_ah_bin();

    let output = Command::new(&ah_bin)
        .args(["codex", "--help"])
        .reliable_output()
        .expect("Failed to run ah codex --help");

    assert!(
        output.status.success(),
        "ah codex --help failed with exit code {:?}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);

    // Verify key flags needed for record wrapping are present
    assert!(
        stdout.contains("--non-interactive"),
        "Missing --non-interactive flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--no-sandbox"),
        "Missing --no-sandbox flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--cwd"),
        "Missing --cwd flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--llm-api"),
        "Missing --llm-api flag in help output:\n{stdout}"
    );
    // Prompt is a positional argument, should appear as [PROMPT] in usage
    assert!(
        stdout.contains("PROMPT") || stdout.contains("prompt"),
        "Missing PROMPT positional arg in help output:\n{stdout}"
    );
}

/// Verify that `ah grok` exposes the flags needed for record wrapping.
#[test]
fn test_grok_wrappable_by_record() {
    let ah_bin = resolve_ah_bin();

    let output = Command::new(&ah_bin)
        .args(["grok", "--help"])
        .reliable_output()
        .expect("Failed to run ah grok --help");

    assert!(
        output.status.success(),
        "ah grok --help failed with exit code {:?}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        stdout.contains("--non-interactive"),
        "Missing --non-interactive flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--no-sandbox"),
        "Missing --no-sandbox flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--cwd"),
        "Missing --cwd flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--llm-api"),
        "Missing --llm-api flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("PROMPT") || stdout.contains("prompt"),
        "Missing PROMPT positional arg in help output:\n{stdout}"
    );
}

/// Verify that `ah agy` exposes the flags needed for record wrapping.
#[test]
fn test_agy_wrappable_by_record() {
    let ah_bin = resolve_ah_bin();

    let output = Command::new(&ah_bin)
        .args(["agy", "--help"])
        .reliable_output()
        .expect("Failed to run ah agy --help");

    assert!(
        output.status.success(),
        "ah agy --help failed with exit code {:?}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        stdout.contains("--non-interactive"),
        "Missing --non-interactive flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--no-sandbox"),
        "Missing --no-sandbox flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--cwd"),
        "Missing --cwd flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--llm-api"),
        "Missing --llm-api flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("PROMPT") || stdout.contains("prompt"),
        "Missing PROMPT positional arg in help output:\n{stdout}"
    );
}

/// Verify that `ah muse` exposes the flags needed for record wrapping
/// (Muse campaign M4).
#[test]
fn test_muse_wrappable_by_record() {
    let ah_bin = resolve_ah_bin();

    let output = Command::new(&ah_bin)
        .args(["muse", "--help"])
        .reliable_output()
        .expect("Failed to run ah muse --help");

    assert!(
        output.status.success(),
        "ah muse --help failed with exit code {:?}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);

    for flag in [
        "--non-interactive",
        "--no-sandbox",
        "--cwd",
        "--llm-api",
        "--muse-model",
    ] {
        assert!(
            stdout.contains(flag),
            "Missing {flag} flag in ah muse help output:\n{stdout}"
        );
    }
    assert!(
        stdout.contains("PROMPT") || stdout.contains("prompt"),
        "Missing PROMPT positional arg in help output:\n{stdout}"
    );
}

/// Verify that all expected agent launcher subcommands exist and respond to --help.
#[test]
fn test_all_agent_launchers_exist() {
    let ah_bin = resolve_ah_bin();

    let agents = [
        "codex",
        "claude",
        "copilot",
        "gemini",
        "goose",
        "grok",
        "muse",
        "zcode",
        // MiniMax Code (campaign M6), under its name and its `mcode` alias.
        "minimax-code",
        "mcode",
        "amp",
        "cursor",
        "opencode",
        "qwen",
        "agy",
    ];

    for agent in agents {
        let output = Command::new(&ah_bin)
            .args([agent, "--help"])
            .reliable_output()
            .unwrap_or_else(|e| panic!("Failed to run ah {} --help: {}", agent, e));

        assert!(
            output.status.success(),
            "ah {} --help failed with exit code {:?}\nstderr: {}",
            agent,
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

// ── Muse Code: `ah muse` against the scenario LLM mock (Muse campaign M4) ───

/// The scenario the Muse M2 tests also run: one scripted `read_file` call on
/// the invented `notes.txt`, then a scripted reply.
const MUSE_SCENARIO: &str = "tests/scenarios/e2e/muse-simple-message.yaml";
const MUSE_SCENARIO_PROMPT: &str = "Read notes.txt and tell me the code word it contains";
const MUSE_SCENARIO_FILE: (&str, &str) = ("notes.txt", "The code word is periwinkle.\n");
const MUSE_SCENARIO_REPLY: &str = "The code word in notes.txt is periwinkle.";
/// An invented key. `META_API_KEY` beats any stored Muse login, so the
/// operator's own session is never consulted.
const MUSE_INVENTED_KEY: &str = "invented-meta-key-for-launcher-test";

/// The real `muse` binary: `AH_MUSE_BINARY` when set (the adapter honours it
/// too), else `muse` on `PATH`.
fn muse_binary() -> Option<PathBuf> {
    match std::env::var_os("AH_MUSE_BINARY") {
        Some(path) if !path.is_empty() => Some(PathBuf::from(path)),
        _ => which::which("muse").ok(),
    }
}

/// A local listener every proxy variable of the launch points at. Any
/// connection to it is a request that tried to go somewhere other than the
/// loopback mock.
struct EgressTripwire {
    port: u16,
    hits: Arc<Mutex<Vec<String>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl EgressTripwire {
    fn start() -> Self {
        use std::io::Read as _;
        use std::sync::atomic::Ordering;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the tripwire");
        listener.set_nonblocking(true).expect("non-blocking tripwire");
        let port = listener.local_addr().expect("tripwire address").port();
        let hits = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread = {
            let (hits, stop) = (hits.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut head = [0u8; 512];
                            let read = stream.read(&mut head).unwrap_or(0);
                            let text = String::from_utf8_lossy(&head[..read]);
                            let line = text.lines().next().unwrap_or("").to_string();
                            hits.lock().expect("tripwire hits").push(line);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(e) => {
                            hits.lock().expect("tripwire hits").push(format!("accept error: {e}"));
                        }
                    }
                }
            })
        };
        Self {
            port,
            hits,
            stop,
            thread: Some(thread),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn hits(&self) -> Vec<String> {
        self.hits.lock().expect("tripwire hits").clone()
    }
}

impl Drop for EgressTripwire {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Every file named `name` under `root`, recursively.
fn files_named(root: &Path, name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(path),
                Ok(kind) if kind.is_file() && entry.file_name() == name => found.push(path),
                _ => {}
            }
        }
    }
    found
}

/// Make `workspace` a git repository with one empty commit, as a launch's
/// working copy expects.
fn init_git_workspace(workspace: &Path) {
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "user.name=Test",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "initial",
        ][..],
    ] {
        let status = Command::new("git").args(args).current_dir(workspace).status().expect("git");
        assert!(status.success(), "git {args:?} failed");
    }
}

/// A unique log file for one run of a launcher scenario test, named after it.
fn launcher_test_log_path(name: &str) -> PathBuf {
    let dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/test-logs/launcher-commands");
    std::fs::create_dir_all(&dir).expect("create launcher test log directory");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    dir.join(format!("{name}-{}-{nonce}.log", std::process::id()))
}

fn muse_test_log_path() -> PathBuf {
    launcher_test_log_path("muse-basic")
}

/// The Muse M4 verification test `launcher_muse_basic_scenario`.
///
/// `ah muse --non-interactive` (recorded: the launcher re-executes itself
/// under the recorder) runs the real `muse exec` against the scenario LLM
/// mock. It passes when the launch exits 0 and prints the scripted reply,
/// Muse's tool really read the invented file (the session log carries the
/// file's content as the tool result), nothing tried to leave loopback, Muse's
/// session landed in Agent Harbor's managed home (not the caller's HOME), and
/// an AHR recording of the session was written whose terminal stream holds
/// the reply.
///
/// A recorded launch starts the local daemon (`ah daemon serve`, which has no
/// idle timeout). The launch therefore runs with this test's own `HOME`
/// (where the daemon writes `daemon.log`), database, pid file and sockets, and
/// [`PrivateDaemonStop`] stops that daemon when the test ends, pass or fail.
///
/// Skips (recorded through `ci_skip_tracker`, never silently) when `muse` is
/// not installed: it joins the dev shell in the Muse campaign's M12.
#[tokio::test]
async fn launcher_muse_basic_scenario() {
    let Some(muse) = muse_binary() else {
        ci_skip_tracker::skip_void!(
            "`muse` (Muse Code) is not on PATH and AH_MUSE_BINARY is unset; this test runs the \
             real binary through `ah muse` against the scenario LLM mock. Install it \
             (llm-agents `muse-code`); it joins the dev shell in \
             milestones/Muse-Build-Integration.milestones.org M12."
        );
    };
    let ah_bin = resolve_ah_bin();
    let log_path = muse_test_log_path();

    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path().join("workspace");
    let fake_home = tmp.path().join("home");
    let ah_home = tmp.path().join("ah-home");
    let sockets = tmp.path().join("sockets");
    for dir in [&workspace, &fake_home, &ah_home, &sockets] {
        std::fs::create_dir_all(dir).expect("create test directory");
    }
    init_git_workspace(&workspace);
    std::fs::write(workspace.join(MUSE_SCENARIO_FILE.0), MUSE_SCENARIO_FILE.1)
        .expect("write the invented file");

    let scenario = resolve_scenario_file(MUSE_SCENARIO);
    let mut proxy = ProxyHandle::spawn(&scenario, "muse", tmp.path())
        .await
        .expect("spawn llm-api-proxy test-server --agent-type muse (cargo build -p llm-api-proxy)");
    let tripwire = EgressTripwire::start();
    let llm_api_url = format!("{}/v1", proxy.base_url());

    let mut cmd = tokio::process::Command::new(&ah_bin);
    cmd.args([
        "muse",
        "--non-interactive",
        "--no-sandbox",
        "--working-copy",
        "in-place",
        "--llm-api",
        &llm_api_url,
        "--cwd",
    ])
    .arg(&workspace)
    .arg(MUSE_SCENARIO_PROMPT)
    .current_dir(&workspace)
    .env("AH_MUSE_BINARY", &muse)
    .env("META_API_KEY", MUSE_INVENTED_KEY)
    .env("_AH_TEST_HOME", &fake_home)
    .env("NO_COLOR", "1")
    .env("NO_PROXY", "127.0.0.1,localhost")
    .env("no_proxy", "127.0.0.1,localhost")
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .kill_on_drop(true);
    for name in [
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "ALL_PROXY",
        "https_proxy",
        "http_proxy",
        "all_proxy",
    ] {
        cmd.env(name, tripwire.url());
    }
    // The ambient session of whoever runs the test is not this launch's.
    for name in [
        "AH_SESSION_ID",
        "AH_TASK_MANAGER_SOCKET",
        "AH_RECORD_OUT_FILE",
    ] {
        cmd.env_remove(name);
    }

    apply_env(cmd.as_std_mut(), &private_daemon_env(tmp.path(), &ah_home));
    // Declared after `tmp`, so it is dropped (stopping the daemon) before the
    // directory holding the daemon's pid file and sockets is removed.
    let mut daemon_stop = PrivateDaemonStop::new(&ah_home);

    let child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {}: {e}", ah_bin.display()));
    let output =
        match tokio::time::timeout(Duration::from_secs(180), child.wait_with_output()).await {
            Ok(result) => result.expect("wait for ah muse"),
            Err(_) => panic!("`ah muse` timed out after 180 seconds"),
        };
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let _ = proxy.kill().await;
    // Stop the launch's daemon before asserting; `Drop` covers a panic above.
    let daemon_leak = daemon_stop.stop_and_verify();
    let hits = tripwire.hits();
    let recordings = files_named(&ah_home.join("recordings"), "recording.ahr");
    let managed_sessions = files_named(&ah_home.join("agents/muse"), "session.jsonl");
    let caller_home_muse = [
        fake_home.join(".config/muse"),
        fake_home.join(".local/share/muse"),
    ];
    std::fs::write(
        &log_path,
        format!(
            "muse={}\nstatus={:?}\ntripwire={hits:?}\nrecordings={recordings:?}\n\
             managed_sessions={managed_sessions:?}\nstdout:\n{stdout}\nstderr:\n{stderr}\n",
            muse.display(),
            output.status.code(),
        ),
    )
    .expect("write test log");
    let hint = format!("test log: {}", log_path.display());

    assert!(
        output.status.success(),
        "ah muse exited with {:?}; {hint}",
        output.status.code()
    );
    assert!(
        stdout.contains(MUSE_SCENARIO_REPLY),
        "ah muse must print the scripted reply on stdout; {hint}"
    );
    assert!(
        hits.is_empty(),
        "a request tried to leave loopback: {hits:?}; {hint}"
    );
    if let Err(leak) = daemon_leak {
        panic!("ah muse left its local daemon behind:\n{leak}\n{hint}");
    }
    assert!(
        !stdout.contains(MUSE_INVENTED_KEY) && !stderr.contains(MUSE_INVENTED_KEY),
        "the key must never be printed; {hint}"
    );
    assert_eq!(
        managed_sessions.len(),
        1,
        "Muse's session must land in Agent Harbor's managed home (AH_HOME/agents/muse); {hint}"
    );
    for root in caller_home_muse {
        assert!(
            !root.exists(),
            "Muse must not write the caller's HOME ({}); {hint}",
            root.display()
        );
    }

    // The scenario's read_file call ran for real: the session log carries
    // the invented file's content (worded differently from the reply) as
    // the tool result.
    let session = std::fs::read_to_string(&managed_sessions[0]).expect("read session.jsonl");
    assert!(
        session.contains(MUSE_SCENARIO_FILE.1.trim_end()),
        "the session log must carry the scripted read_file result; {hint}"
    );

    // A recorded session: one AHR file whose terminal stream holds the reply.
    assert_eq!(
        recordings.len(),
        1,
        "exactly one AHR recording expected; {hint}"
    );
    let replay = ah_recorder::replay_ahr_file(&recordings[0])
        .unwrap_or_else(|e| panic!("replay {}: {e}; {hint}", recordings[0].display()));
    let terminal: Vec<u8> = replay
        .events
        .iter()
        .filter_map(|event| match event {
            ah_recorder::AhrEvent::Data { data, .. } => Some(data.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    assert!(
        String::from_utf8_lossy(&terminal).contains(MUSE_SCENARIO_REPLY),
        "the AHR recording's terminal stream must hold the scripted reply; {hint}"
    );
}

// ── ZCode: `ah zcode` against the scenario LLM mock (ZCode campaign M6) ────

/// One scripted `Read` call on the invented `notes.txt`, then a scripted reply.
const ZCODE_SCENARIO: &str = "tests/scenarios/e2e/zcode-simple-message.yaml";
const ZCODE_SCENARIO_PROMPT: &str = "Read notes.txt and tell me the code word it contains";
const ZCODE_SCENARIO_FILE: (&str, &str) = ("notes.txt", "The code word is marigold.\n");
const ZCODE_SCENARIO_REPLY: &str = "The code word in notes.txt is marigold.";

/// The real ZCode CLI: `AH_ZCODE_BINARY` when set (the adapter honours it
/// too), else `zcode` on `PATH` when that answers as the CLI. The ZCode
/// desktop app installs an Electron launcher under the same name, which opens
/// the desktop window for any argument, `--version` included
/// (`specs/3rd-Party-Agents/Zai-ZCode.md` § "Identifying the first-party
/// agent"). A PATH match is therefore inspected without being run first
/// (`ah_agents::zcode_probe`), and only then must it prove itself by printing
/// a bare CLI version.
fn zcode_cli_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AH_ZCODE_BINARY").filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let found = which::which("zcode").ok()?;
    ah_agents::zcode_probe::check_probe_target(&found).ok()?;
    let output = Command::new(&found).arg("--version").reliable_output().ok()?;
    let version = String::from_utf8_lossy(&output.stdout);
    let version = version.trim();
    (output.status.success()
        && !version.is_empty()
        && version.split('.').all(|part| part.chars().all(|c| c.is_ascii_digit())))
    .then_some(found)
}

/// The ZCode M6 verification test `launcher_zcode_basic_scenario`.
///
/// `ah zcode --non-interactive` (recorded: the launcher re-executes itself
/// under the recorder) runs the real `zcode --prompt` against the scenario
/// LLM mock. It passes when the launch exits 0 and prints the scripted reply,
/// ZCode's `Read` really read the invented file (its session store holds the
/// file's content, worded differently from the reply, as the tool result),
/// nothing reached the tripwire behind the generic proxy variables, ZCode's
/// session store landed in Agent Harbor's managed home (not the caller's
/// HOME), and an AHR recording of the session holds the reply.
///
/// ZCode's own `ZCODE_HTTP_PROXY` is removed rather than pointed at the
/// tripwire: ZCode sends its model requests through it even to a loopback
/// endpoint (it ignores `NO_PROXY`) and retries a refused request for minutes
/// (measured with 0.18.0; spec § Measured behaviour), so the tripwire would
/// only stall the turn. Its start-up CDN fetch does not use that variable
/// either, so this test cannot observe it; routing it is campaign M17's.
///
/// Skips (recorded through `ci_skip_tracker`, never silently) when no ZCode
/// CLI is available: it is built from source until the campaign's M15
/// packages it.
#[tokio::test]
async fn launcher_zcode_basic_scenario() {
    let Some(zcode) = zcode_cli_binary() else {
        ci_skip_tracker::skip_void!(
            "no ZCode CLI: AH_ZCODE_BINARY is unset and no `zcode` on PATH answers as the CLI \
             (the desktop app's launcher does not); this test runs the real CLI through \
             `ah zcode` against the scenario LLM mock. It is built from source until \
             milestones/2026-11-23-Zai-ZCode-Integration.milestones.org M15 packages it."
        );
    };
    let ah_bin = resolve_ah_bin();
    let log_path = launcher_test_log_path("zcode-basic");

    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path().join("workspace");
    let fake_home = tmp.path().join("home");
    let ah_home = tmp.path().join("ah-home");
    let sockets = tmp.path().join("sockets");
    for dir in [&workspace, &fake_home, &ah_home, &sockets] {
        std::fs::create_dir_all(dir).expect("create test directory");
    }
    init_git_workspace(&workspace);
    std::fs::write(workspace.join(ZCODE_SCENARIO_FILE.0), ZCODE_SCENARIO_FILE.1)
        .expect("write the invented file");

    let scenario = resolve_scenario_file(ZCODE_SCENARIO);
    let mut proxy = ProxyHandle::spawn(&scenario, "zcode", tmp.path()).await.expect(
        "spawn llm-api-proxy test-server --agent-type zcode (cargo build -p llm-api-proxy)",
    );
    let tripwire = EgressTripwire::start();
    // ZCode appends `/v1/messages` to an Anthropic base URL, so the endpoint
    // is the server's origin.
    let llm_api_url = proxy.base_url();

    let mut cmd = tokio::process::Command::new(&ah_bin);
    cmd.args([
        "zcode",
        "--non-interactive",
        "--no-sandbox",
        "--working-copy",
        "in-place",
        "--llm-api",
        &llm_api_url,
        "--cwd",
    ])
    .arg(&workspace)
    .arg(ZCODE_SCENARIO_PROMPT)
    .current_dir(&workspace)
    .env("AH_ZCODE_BINARY", &zcode)
    .env("_AH_TEST_HOME", &fake_home)
    .env("NO_COLOR", "1")
    .env("NO_PROXY", "127.0.0.1,localhost")
    .env("no_proxy", "127.0.0.1,localhost")
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .kill_on_drop(true);
    // ZCode ignores the generic proxy variables (any use of them is a
    // regression this catches); its own proxy variable is removed below.
    for name in [
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "ALL_PROXY",
        "https_proxy",
        "http_proxy",
        "all_proxy",
    ] {
        cmd.env(name, tripwire.url());
    }
    for name in [
        "AH_SESSION_ID",
        "AH_TASK_MANAGER_SOCKET",
        "AH_RECORD_OUT_FILE",
        "ZCODE_CREDENTIAL_SECRET",
        "ZCODE_CREDENTIAL_SECRET_FILE",
        "ZCODE_HTTP_PROXY",
        "ZCODE_AGENT_CA_CERT",
    ] {
        cmd.env_remove(name);
    }

    apply_env(cmd.as_std_mut(), &private_daemon_env(tmp.path(), &ah_home));
    let mut daemon_stop = PrivateDaemonStop::new(&ah_home);

    let child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {}: {e}", ah_bin.display()));
    // A timeout drops (and so kills) the launch; what is known then is still
    // written to the log before the test fails.
    let waited = tokio::time::timeout(Duration::from_secs(240), child.wait_with_output()).await;
    let _ = proxy.kill().await;
    let daemon_leak = daemon_stop.stop_and_verify();
    let hits = tripwire.hits();
    let recordings = files_named(&ah_home.join("recordings"), "recording.ahr");
    let managed_stores = files_named(&ah_home.join("agents/zcode"), "db.sqlite");
    let (status, stdout, stderr) = match &waited {
        Ok(Ok(output)) => (
            format!("{:?}", output.status.code()),
            String::from_utf8_lossy(&output.stdout).to_string(),
            String::from_utf8_lossy(&output.stderr).to_string(),
        ),
        Ok(Err(e)) => (format!("wait failed: {e}"), String::new(), String::new()),
        Err(_) => (
            "timed out after 240 s".to_string(),
            String::new(),
            String::new(),
        ),
    };
    std::fs::write(
        &log_path,
        format!(
            "zcode={}\nstatus={status}\ntripwire={hits:?}\nrecordings={recordings:?}\n\
             managed_stores={managed_stores:?}\nstdout:\n{stdout}\nstderr:\n{stderr}\n",
            zcode.display(),
        ),
    )
    .expect("write test log");
    let hint = format!("test log: {}", log_path.display());
    let output = match waited {
        Ok(Ok(output)) => output,
        _ => panic!("`ah zcode` did not finish: {status}; {hint}"),
    };

    assert!(
        output.status.success(),
        "ah zcode exited with {:?}; {hint}",
        output.status.code()
    );
    assert!(
        stdout.contains(ZCODE_SCENARIO_REPLY),
        "ah zcode must print the scripted reply on stdout; {hint}"
    );
    assert!(
        hits.is_empty(),
        "a request went through a generic proxy variable: {hits:?}; {hint}"
    );
    if let Err(leak) = daemon_leak {
        panic!("ah zcode left its local daemon behind:\n{leak}\n{hint}");
    }
    assert_eq!(
        managed_stores.len(),
        1,
        "ZCode's session store must land in Agent Harbor's managed home \
         (AH_HOME/agents/zcode); {hint}"
    );
    assert!(
        !fake_home.join(".zcode").exists(),
        "ZCode must not write the caller's HOME; {hint}"
    );

    // The scenario's Read call ran for real: the store (or its write-ahead
    // log, which may not be checkpointed yet) holds the invented file's
    // content as the tool result.
    let store = &managed_stores[0];
    let wal = store.with_file_name("db.sqlite-wal");
    let needle = ZCODE_SCENARIO_FILE.1.trim_end().as_bytes();
    let holds = |path: &Path| {
        std::fs::read(path).is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
    };
    assert!(
        holds(store) || holds(&wal),
        "ZCode's session store must hold the scripted Read result; {hint}"
    );

    assert_eq!(
        recordings.len(),
        1,
        "exactly one AHR recording expected; {hint}"
    );
    let replay = ah_recorder::replay_ahr_file(&recordings[0])
        .unwrap_or_else(|e| panic!("replay {}: {e}; {hint}", recordings[0].display()));
    let terminal: Vec<u8> = replay
        .events
        .iter()
        .filter_map(|event| match event {
            ah_recorder::AhrEvent::Data { data, .. } => Some(data.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    assert!(
        String::from_utf8_lossy(&terminal).contains(ZCODE_SCENARIO_REPLY),
        "the AHR recording's terminal stream must hold the scripted reply; {hint}"
    );
}
