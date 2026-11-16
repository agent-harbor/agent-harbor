// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! The ACP access point owns the lifetime of the adapters it starts
//! (`specs/ACP.md` § "Adapter Process Lifetime"; issue
//! `2026-11-14-the-access-point-never-stops-the-acp-adapters-it-starts`):
//!
//! * an orderly stop (`SIGTERM`, `SIGINT`, `SIGHUP` to `ah agent
//!   access-point`; `SIGTERM` to `ah server start`, as a hot upgrade's drain
//!   sends it) retires every adapter's process group before the process exits;
//! * a `SIGKILL`ed access point's adapters are retired within the bound by
//!   their group watchdogs;
//! * an adapter whose last session left is retired after the idle timeout,
//!   and the next session gets a fresh one; a session that joins it within
//!   that window keeps it.
//!
//! Each test runs the real `ah` binary and talks ACP to it over its Unix
//! socket, as a client would.
//!
//! # Mocks
//!
//! - **Stand-in adapter.** A Python script, `stubborn-acp`, which answers
//!   `initialize`, `session/new` and `session/prompt`, and is built to defeat
//!   every courtesy the rule must not depend on: it ignores `SIGTERM`,
//!   `SIGHUP` and `SIGINT`, it keeps running after its standard input closes,
//!   and for each session it starts a payload in its process group (as
//!   `claude-agent-acp` starts Claude Code) that ignores the same signals.
//!   Justification: the property under test is the access point's retirement
//!   of an adapter that does *not* end itself; the real `claude-agent-acp`
//!   0.52.0 exits on end of input (it would pass with no fix at all), and it
//!   needs a Claude login and quota. The stand-in names no agent Agent Harbor
//!   knows, so no account is selected for it (`ACP.md` § "Credentials") and
//!   the test stays off every credential. It records its PID, its process
//!   group and its payload's PID for each session, which is how the test
//!   finds the processes to watch. The model probe at startup also runs it
//!   (outside any group of its own), so it starts a payload only for a real
//!   session (`_meta.sessionId` present), which the probe never sends.
//!
//! The tests signal only processes they started: the access point they
//! spawned, and, in the guard that runs if a test fails, the adapter group
//! and payload the stand-in recorded (both started by that access point), so
//! a failing run leaves nothing behind.
//!
//! Every location the server could write (HOME, AH_HOME, XDG_*,
//! AH_SOCKET_DIR, the log, the PID file and its sockets) is in the test's
//! directory.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

const STEP: Duration = Duration::from_secs(60);

/// The retirement bound the spec states for an adapter group once its
/// retirement begins (`ACP.md` § "Adapter Process Lifetime"): two seconds
/// for the adapter to act on its closed input, one second after `SIGTERM`.
const RETIREMENT_BOUND: Duration = ah_agents::agent_process_group::RETIREMENT_BOUND;

/// What the tests allow beyond [`RETIREMENT_BOUND`] for the killed access
/// point: the watchdog notices the end of file at once, or its parent check
/// within a second; the rest is scheduling slack on a loaded host.
const KILLED_SLACK: Duration = Duration::from_secs(3);

/// The bound the spec states for a killed access point's adapters: 4 s from
/// the kill (`ACP.md` § "Adapter Process Lifetime"), plus one second of
/// scheduling slack for a loaded test host.
const KILLED_BOUND: Duration = Duration::from_secs(5);

/// The longest the retirement of a stopping access point's adapters may
/// take, as the access point logs it ("retired the access point's adapters",
/// `elapsed_ms`): the retirement's own bound plus one second of scheduling
/// slack. A retirement that goes past its watchdog (the watchdog did not act
/// on its input) takes at least `RETIREMENT_BOUND` + 2 s for the watchdog +
/// 1 s for the direct `SIGTERM` and fails this. Measured inside the process,
/// so a loaded host's signal delivery and runtime start-up do not count.
const RETIREMENT_ELAPSED_BOUND: Duration = Duration::from_secs(4);

/// A sanity cap on a whole orderly stop, from the signal to the process's
/// exit: the retirement plus the process's own start-up (a stop can arrive
/// while the unified runtime is still starting) and teardown on a loaded
/// host. The retirement itself is bounded by [`RETIREMENT_ELAPSED_BOUND`].
const ORDERLY_STOP_BOUND: Duration = Duration::from_secs(10);

/// How soon after the access point's own exit an orderly stop must have left
/// no member of an adapter's group: the stop retires the groups *before* the
/// process exits, so only the reaping of the last members by their new parent
/// remains. That alone does not prove the retirement was orderly (a process
/// that exits normally also drops its adapter handles, which kill the leader,
/// and the group watchdog then ends the rest), so the orderly tests also
/// check the escalation ([`World::assert_retired_in_order`]).
const AFTER_EXIT_SLACK: Duration = Duration::from_millis(700);

/// One adapter process the stand-in recorded for a real session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Adapter {
    pid: libc::pid_t,
    group: libc::pid_t,
    payload: libc::pid_t,
}

/// The test's private world.
struct World {
    dir: TempDir,
    home: PathBuf,
    ah_home: PathBuf,
    sockets: PathBuf,
    adapter: PathBuf,
    record: PathBuf,
    log: PathBuf,
}

impl World {
    fn new() -> Self {
        let dir = TempDir::new().expect("test directory");
        let base = dir.path().to_path_buf();
        let home = base.join("home");
        let ah_home = base.join("ah-home");
        // Unix socket paths must stay short: keep them under the root.
        let sockets = base.join("s");
        let bin = base.join("bin");
        for path in [&home, &ah_home, &sockets, &bin] {
            std::fs::create_dir_all(path).expect("create test directory");
        }
        let record = base.join("adapters.jsonl");
        let adapter = bin.join("stubborn-acp");
        write_adapter(&adapter, &record);
        Self {
            dir,
            home,
            ah_home,
            sockets,
            adapter,
            record,
            log: base.join("access-point.log"),
        }
    }

    /// The environment every server process of the test gets.
    fn isolate(&self, command: &mut Command, extra_env: &[(&str, &str)]) {
        command
            .current_dir(&self.home)
            .env("HOME", &self.home)
            .env(ah_core::AH_TEST_HOME_ENV, &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("AH_HOME", &self.ah_home)
            .env("AH_SOCKET_DIR", &self.sockets)
            .env("AH_LOG_LEVEL", "debug")
            // The tests read the server's log, whose filter is `RUST_LOG`
            // when that is set; an agent session that runs the suite exports
            // `RUST_LOG=error`, which would leave the log empty.
            .env_remove("RUST_LOG")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_ACP_AGENT_CMD")
            .env_remove("AH_LLM_PROXY_URL")
            .env_remove("AH_ACCESS_POINT_ADAPTER_IDLE_TIMEOUT_SECS")
            .env_remove("AH_ACCESS_POINT_SESSION_IDLE_TIMEOUT_SECS")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        for (name, value) in extra_env {
            command.env(name, value);
        }
    }

    /// Start `ah agent access-point` serving the stand-in adapter, and wait
    /// for its socket.
    async fn start_access_point(&self, extra_env: &[(&str, &str)]) -> (Child, PathBuf) {
        let uds = self.sockets.join("acp.sock");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .arg("--log-file")
            .arg(&self.log)
            .args(["agent", "access-point", "--acp-uds"])
            .arg(&uds)
            .args([
                "--acp-standard-agents",
                "false",
                "--fs-snapshots",
                "disable",
                "--acp-agent-cmd",
            ])
            .arg(&self.adapter);
        self.isolate(&mut command, extra_env);
        let child = command.spawn().expect("start the access point");
        self.wait_for_socket(child, uds).await
    }

    /// The PID file of the test's `ah server start`.
    fn server_pid_file(&self) -> PathBuf {
        self.dir.path().join("server").join("daemon.pid")
    }

    /// Start `ah server start` (REST off, fleet on loopback, the access-point
    /// loop serving the stand-in adapter), and wait for its ACP socket.
    async fn start_server(&self) -> (Child, PathBuf) {
        let (child, uds) = self.spawn_server(None);
        self.wait_for_socket(child, uds).await
    }

    /// Spawn `ah server start` as [`Self::start_server`] does, as the
    /// hot-upgrade successor of the server whose PID file is `upgrade_from`
    /// when given; the child and its ACP socket path.
    fn spawn_server(&self, upgrade_from: Option<&Path>) -> (Child, PathBuf) {
        let uds = self.sockets.join("acp.sock");
        let state = self.dir.path().join("server");
        std::fs::create_dir_all(&state).expect("create the server's state directory");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .arg("--log-file")
            .arg(&self.log)
            .args([
                "server",
                "start",
                "--no-rest",
                "--fleet-listen",
                "127.0.0.1:0",
            ])
            .args([
                "--acp-standard-agents=false",
                "--fs-snapshots",
                "disable",
                "--acp-agent-cmd",
            ])
            .arg(&self.adapter)
            .arg("--acp-uds")
            .arg(&uds)
            .arg("--pid-file")
            .arg(state.join("daemon.pid"))
            .arg("--control-sock")
            .arg(self.sockets.join("d.sock"))
            .arg("--task-manager-sock")
            .arg(self.sockets.join("tm.sock"))
            .arg("--webui-pid-file")
            .arg(state.join("webui.pid"))
            .arg("--recordings-dir")
            .arg(state.join("recordings"))
            .env("AH_DAEMON_DB_PATH", state.join("daemon.sqlite"));
        if let Some(predecessor) = upgrade_from {
            command.arg("--upgrade-from").arg(predecessor);
        }
        self.isolate(&mut command, &[]);
        (command.spawn().expect("start the server"), uds)
    }

    async fn wait_for_socket(&self, mut child: Child, uds: PathBuf) -> (Child, PathBuf) {
        let started = Instant::now();
        while !uds.exists() {
            if let Some(status) = child.try_wait().expect("probe the server") {
                panic!(
                    "the server exited with {status} before listening; log:\n{}",
                    self.log_text()
                );
            }
            assert!(
                started.elapsed() < STEP,
                "no ACP socket after {STEP:?}; log:\n{}",
                self.log_text()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        (child, uds)
    }

    /// The adapters the stand-in recorded for real sessions, in order.
    fn adapters(&self) -> Vec<Adapter> {
        std::fs::read_to_string(&self.record)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|entry| entry["event"] == "session")
            .map(|entry| Adapter {
                pid: entry["pid"].as_i64().expect("pid") as libc::pid_t,
                group: entry["pgid"].as_i64().expect("pgid") as libc::pid_t,
                payload: entry["payload"].as_i64().expect("payload") as libc::pid_t,
            })
            .collect()
    }

    /// The adapter of the latest real session, once the stand-in recorded it.
    async fn latest_adapter(&self) -> Adapter {
        let deadline = Instant::now() + STEP;
        loop {
            if let Some(adapter) = self.adapters().last() {
                return *adapter;
            }
            assert!(
                Instant::now() < deadline,
                "the stand-in recorded no session"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// Wait until the log says the session `session` was cleaned up as stale.
    async fn wait_for_stale_cleanup(&self, session: &str) -> Instant {
        let deadline = Instant::now() + STEP;
        loop {
            if self
                .log_text()
                .lines()
                .any(|line| line.contains("cleaning up stale session") && line.contains(session))
            {
                return Instant::now();
            }
            assert!(
                Instant::now() < deadline,
                "session {session} was never cleaned up as stale; log:\n{}",
                self.log_text()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl World {
    /// Whether the stand-in adapter `pid` recorded the end of its input: the
    /// access point's goodbye, which an orderly retirement gives before any
    /// signal.
    fn saw_end_of_input(&self, pid: libc::pid_t) -> bool {
        std::fs::read_to_string(&self.record)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|entry| entry["event"] == "end-of-input" && entry["pid"] == json!(pid))
    }

    /// Require that `adapter` was retired in order, as the stand-in ignores
    /// every courtesy: its input closed first (it recorded the end of input),
    /// and the stop that retired it took the whole escalation, since neither
    /// the end of input nor `SIGTERM` ends it. A process that merely exits
    /// and lets its runtime kill the adapter's leader does neither.
    ///
    /// It must also have been retired by its group watchdog within the
    /// bound: the access point's fallback (signalling the group itself once
    /// the watchdog overran) is logged, and the retirement then overruns
    /// [`RETIREMENT_ELAPSED_BOUND`].
    fn assert_retired_in_order(&self, adapter: Adapter, stop_took: Duration) {
        eprintln!("the orderly stop took {stop_took:?}");
        assert!(
            self.saw_end_of_input(adapter.pid),
            "the adapter's input was not closed before it was killed; log:\n{}",
            self.log_text()
        );
        let escalation = ah_agents::agent_process_group::INPUT_CLOSE_GRACE
            + ah_agents::agent_process_group::TERMINATION_GRACE;
        assert!(
            stop_took + Duration::from_millis(100) >= escalation,
            "the stop took {stop_took:?}: the adapter was not given its grace ({escalation:?})"
        );
        let log = self.log_text();
        assert!(
            !log.contains("group watchdog did not finish"),
            "the group watchdog did not retire the adapter; log:\n{log}"
        );
        let retirement = retirement_elapsed(&log)
            .unwrap_or_else(|| panic!("the access point logged no retirement; log:\n{log}"));
        eprintln!("the retirement took {retirement:?}");
        assert!(
            retirement <= RETIREMENT_ELAPSED_BOUND,
            "the retirement took {retirement:?}, beyond {RETIREMENT_ELAPSED_BOUND:?}; log:\n{log}"
        );
        assert!(
            stop_took <= ORDERLY_STOP_BOUND,
            "the stop took {stop_took:?}, beyond {ORDERLY_STOP_BOUND:?}; log:\n{log}"
        );
    }
}

/// The longest retirement of adapters the access point logged
/// ("retired the access point's adapters ... elapsed_ms=N"). The log file
/// carries ANSI styling around field names (`elapsed_ms` and its `=`), which
/// is removed first.
fn retirement_elapsed(log: &str) -> Option<Duration> {
    without_ansi_styling(log)
        .lines()
        .filter(|line| line.contains("retired the access point's adapters"))
        .filter_map(|line| {
            let (_, rest) = line.split_once("elapsed_ms=")?;
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u64>().ok().map(Duration::from_millis)
        })
        .max()
}

/// `text` without its ANSI CSI sequences (`ESC [ params letter`), the
/// styling a log writer adds; see ECMA-48 § 5.4,
/// <https://ecma-international.org/publications-and-standards/standards/ecma-48/>.
fn without_ansi_styling(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain
}

/// Kills, when a test fails, whatever adapter group and payload the stand-in
/// recorded and is still alive: only those, which the test's own access
/// point started. A passing test has retired them all and signals nothing,
/// since by then their IDs may name unrelated processes. A failing one
/// signals a recorded group only while the recorded payload is still its
/// member (the payload's PID and the group's ID both still name what the
/// stand-in recorded), and the payload only while it is in that group.
struct Leftovers<'a>(&'a World);

impl Drop for Leftovers<'_> {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        for adapter in self.0.adapters() {
            // SAFETY: a process-group query.
            let payload_group = unsafe { libc::getpgid(adapter.payload) };
            if payload_group != adapter.group || !runs(adapter.payload) {
                continue;
            }
            eprintln!("killing leftover adapter group {}", adapter.group);
            // SAFETY: the group the stand-in recorded as its own, which the
            // payload it recorded starting still belongs to.
            unsafe { libc::kill(-adapter.group, libc::SIGKILL) };
        }
    }
}

/// Install the stand-in adapter at `path`, recording to `record`.
fn write_adapter(path: &Path, record: &Path) {
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, signal, subprocess, sys, time

RECORD = {record:?}
for number in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
    signal.signal(number, signal.SIG_IGN)

def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()

def note(entry):
    with open(RECORD, "a") as handle:
        handle.write(json.dumps(entry) + "\n")

while True:
    line = sys.stdin.readline()
    if not line:
        break
    try:
        message = json.loads(line)
    except ValueError:
        continue
    method = message.get("method")
    ident = message.get("id")
    params = message.get("params") or {{}}
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": ident, "result": {{
            "protocolVersion": 1, "agentCapabilities": {{}}, "authMethods": [],
            "agentInfo": {{"name": "stubborn-acp"}}}}}})
    elif method == "session/new":
        offered = (params.get("_meta") or {{}}).get("sessionId")
        session = offered or "probe-session"
        if offered:
            # A busy payload in the adapter's group, deaf to the polite
            # signals, as Claude Code is under claude-agent-acp.
            payload = subprocess.Popen(
                ["/bin/sh", "-c", "trap '' TERM HUP INT; while :; do sleep 1; done"],
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
            note({{"event": "session", "session": session, "pid": os.getpid(),
                   "pgid": os.getpgrp(), "payload": payload.pid}})
        send({{"jsonrpc": "2.0", "id": ident, "result": {{"sessionId": session}}}})
    elif method == "session/prompt":
        send({{"jsonrpc": "2.0", "id": ident, "result": {{"stopReason": "end_turn"}}}})
    elif ident is not None and method is not None:
        send({{"jsonrpc": "2.0", "id": ident,
               "error": {{"code": -32601, "message": "not implemented"}}}})

# End of input is not the end of this adapter: it runs on, as an adapter busy
# in a tool call or written not to notice would.
note({{"event": "end-of-input", "pid": os.getpid()}})
while True:
    time.sleep(1)
"#,
        record = record.display().to_string(),
    );
    std::fs::write(path, script).expect("write the stand-in adapter");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .expect("make the stand-in adapter executable");
}

/// Whether `pid` is a running process (a zombie does not run).
fn runs(pid: libc::pid_t) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(") ")
                .and_then(|(_, fields)| fields.chars().next())
                .is_some_and(|state| state != 'Z' && state != 'X')
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: signal 0 only probes. Darwin answers ESRCH for a zombie.
        let signalled = unsafe { libc::kill(pid, 0) } == 0;
        signalled || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

/// Whether the process group `group` has a member that runs. Darwin answers
/// a group of zombies with EPERM, Linux with success; the members the test
/// knows are checked one by one for that reason.
fn group_has_members(group: libc::pid_t) -> bool {
    // SAFETY: signal 0 only probes.
    unsafe { libc::kill(-group, 0) == 0 }
}

/// Whether anything of `adapter` still runs: its leader, its payload, or any
/// other member of its group (the group watchdog among them).
fn adapter_runs(adapter: Adapter) -> bool {
    runs(adapter.pid)
        || runs(adapter.payload)
        || (group_has_members(adapter.group) && cfg!(not(target_os = "linux")))
        || linux_group_runs(adapter.group)
}

/// Linux: whether a running (non-zombie) process is in `group`.
fn linux_group_runs(group: libc::pid_t) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_dir("/proc").into_iter().flatten().flatten().any(|entry| {
            let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<i32>().ok())
            else {
                return false;
            };
            std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
                let Some((_, fields)) = stat.rsplit_once(") ") else {
                    return false;
                };
                let mut fields = fields.split(' ');
                let state = fields.next().unwrap_or("Z");
                let _ppid = fields.next();
                let pgrp = fields.next().and_then(|value| value.parse::<i32>().ok());
                state != "Z" && state != "X" && pgrp == Some(group)
            })
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = group;
        false
    }
}

/// Wait until nothing of `adapter` runs, at most `bound`; how long it took,
/// or `None` if it still runs.
async fn wait_until_gone(adapter: Adapter, bound: Duration) -> Option<Duration> {
    let started = Instant::now();
    loop {
        if !adapter_runs(adapter) {
            return Some(started.elapsed());
        }
        if started.elapsed() >= bound {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// An ACP client connection to the access point.
struct Client {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
    next_id: u64,
}

impl Client {
    /// Connect, `initialize`, then `session/new`; the client and its session.
    async fn open_session(uds: &Path) -> (Self, String) {
        let stream = UnixStream::connect(uds).await.expect("connect to the access point");
        let (read, writer) = stream.into_split();
        let mut client = Self {
            reader: BufReader::new(read),
            writer,
            next_id: 1,
        };
        let init = client
            .request(
                "initialize",
                json!({"protocolVersion": 1, "clientCapabilities": {}}),
            )
            .await;
        assert!(init.get("result").is_some(), "initialize failed: {init}");
        let answer = client.request("session/new", json!({"mcpServers": []})).await;
        let session = answer["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("session/new failed: {answer}"))
            .to_string();
        (client, session)
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.writer
            .write_all(format!("{message}\n").as_bytes())
            .await
            .expect("send to the access point");
        let deadline = Instant::now() + STEP;
        loop {
            let mut line = String::new();
            let read = tokio::time::timeout_at(deadline.into(), self.reader.read_line(&mut line))
                .await
                .unwrap_or_else(|_| panic!("no answer to {method} within {STEP:?}"))
                .expect("read from the access point");
            assert!(
                read > 0,
                "the access point closed the connection before answering {method}"
            );
            let Ok(answer) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if answer.get("id") == Some(&json!(id)) && answer.get("method").is_none() {
                return answer;
            }
        }
    }

    /// A prompt round-trip on `session`: client activity that keeps the
    /// session from going stale.
    async fn ping(&mut self, session: &str) {
        let answer = self
            .request(
                "session/prompt",
                json!({"sessionId": session, "prompt": [{"type": "text", "text": "ping"}]}),
            )
            .await;
        assert_eq!(
            answer["result"]["stopReason"], "end_turn",
            "ping failed: {answer}"
        );
    }
}

/// Send `signal` to the access point (or server) the test started.
fn signal(child: &Child, signal: libc::c_int) {
    let pid = child.id().expect("the server runs") as libc::pid_t;
    // SAFETY: the process this test spawned and has not reaped.
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0, "signal the server");
}

/// Open a session, check the stand-in really is stubborn, stop the access
/// point with `stop`, and require that its adapter's group was retired before
/// the access point exited.
async fn orderly_stop_retires_the_adapter(stop: libc::c_int) {
    let world = World::new();
    let _leftovers = Leftovers(&world);
    let (mut server, uds) = world.start_access_point(&[]).await;
    let (client, _session) = Client::open_session(&uds).await;
    let adapter = world.latest_adapter().await;
    assert_eq!(
        adapter.group, adapter.pid,
        "the adapter leads its own group"
    );
    assert!(adapter_runs(adapter), "the adapter runs");

    let stopped = Instant::now();
    signal(&server, stop);
    let status = tokio::time::timeout(STEP, server.wait())
        .await
        .expect("the access point exits after an orderly stop")
        .expect("reap the access point");
    let exited = Instant::now();
    assert!(
        status.success(),
        "an orderly stop ends the access point with status 0, got {status}; log:\n{}",
        world.log_text()
    );
    let gone = wait_until_gone(adapter, AFTER_EXIT_SLACK).await;
    assert!(
        gone.is_some(),
        "the adapter's group was not retired before the access point exited \
         (signal {stop}); still running {:?} after its exit; log:\n{}",
        exited.elapsed(),
        world.log_text()
    );
    world.assert_retired_in_order(adapter, exited - stopped);
    drop(client);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn sigterm_retires_the_adapters_before_the_access_point_exits() {
    orderly_stop_retires_the_adapter(libc::SIGTERM).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn sigint_retires_the_adapters_before_the_access_point_exits() {
    orderly_stop_retires_the_adapter(libc::SIGINT).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn sighup_retires_the_adapters_before_the_access_point_exits() {
    orderly_stop_retires_the_adapter(libc::SIGHUP).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn a_killed_access_points_adapters_end_within_the_bound() {
    let world = World::new();
    let _leftovers = Leftovers(&world);
    let (mut server, uds) = world.start_access_point(&[]).await;
    let (client, _session) = Client::open_session(&uds).await;
    let adapter = world.latest_adapter().await;
    assert!(adapter_runs(adapter), "the adapter runs");

    signal(&server, libc::SIGKILL);
    server.wait().await.expect("reap the killed access point");
    let bound = KILLED_BOUND;
    let gone = wait_until_gone(adapter, bound).await;
    assert!(
        gone.is_some(),
        "the killed access point's adapter (and its payload) still run {bound:?} later"
    );
    eprintln!("adapter gone {gone:?} after the access point was killed");
    // It ran on after its input closed and was ended anyway.
    let record = std::fs::read_to_string(&world.record).unwrap_or_default();
    assert!(
        record.contains("end-of-input"),
        "negative control: the stand-in outlived the end of its input"
    );
    drop(client);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn server_shutdown_retires_the_adapters_before_the_server_exits() {
    let world = World::new();
    let _leftovers = Leftovers(&world);
    let (mut server, uds) = world.start_server().await;
    let (client, _session) = Client::open_session(&uds).await;
    let adapter = world.latest_adapter().await;
    assert!(adapter_runs(adapter), "the adapter runs");

    // The signal an operator's stop and a hot upgrade's drain both send.
    let stopped = Instant::now();
    signal(&server, libc::SIGTERM);
    tokio::time::timeout(STEP, server.wait())
        .await
        .expect("the server exits after SIGTERM")
        .expect("reap the server");
    let stop_took = stopped.elapsed();
    let gone = wait_until_gone(adapter, AFTER_EXIT_SLACK).await;
    assert!(
        gone.is_some(),
        "the server's adapter was not retired before the server exited; log:\n{}",
        world.log_text()
    );
    world.assert_retired_in_order(adapter, stop_took);
    drop(client);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn an_idle_adapter_is_retired_and_the_next_session_gets_a_fresh_one() {
    const ADAPTER_IDLE: Duration = Duration::from_secs(3);
    let world = World::new();
    let _leftovers = Leftovers(&world);
    let (mut server, uds) = world
        .start_access_point(&[
            ("AH_ACCESS_POINT_ADAPTER_IDLE_TIMEOUT_SECS", "3"),
            ("AH_ACCESS_POINT_SESSION_IDLE_TIMEOUT_SECS", "1"),
        ])
        .await;
    let (client, session) = Client::open_session(&uds).await;
    let first = world.latest_adapter().await;
    drop(client);

    // The session goes stale and leaves; the adapter then has none.
    let left = world.wait_for_stale_cleanup(&session).await;
    let bound = ADAPTER_IDLE + RETIREMENT_BOUND + KILLED_SLACK;
    let gone = wait_until_gone(first, bound).await;
    assert!(
        gone.is_some(),
        "the adapter with no sessions still runs {bound:?} after its last session left; log:\n{}",
        world.log_text()
    );
    assert!(
        left.elapsed() >= ADAPTER_IDLE,
        "the adapter was retired before its idle timeout ({:?})",
        left.elapsed()
    );
    assert!(
        server.try_wait().expect("probe the access point").is_none(),
        "the access point runs on"
    );

    // The next session of the same account starts a fresh adapter.
    let (_client, _session) = Client::open_session(&uds).await;
    let adapters = world.adapters();
    assert_eq!(
        adapters.len(),
        2,
        "a second adapter was started: {adapters:?}"
    );
    let second = adapters[1];
    assert_ne!(second.pid, first.pid, "the retired adapter was not reused");
    assert!(adapter_runs(second), "the fresh adapter runs");
    signal(&server, libc::SIGTERM);
    let _ = tokio::time::timeout(STEP, server.wait()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn a_session_joining_in_the_idle_window_keeps_the_adapter() {
    const ADAPTER_IDLE: Duration = Duration::from_secs(4);
    let world = World::new();
    let _leftovers = Leftovers(&world);
    let (mut server, uds) = world
        .start_access_point(&[
            ("AH_ACCESS_POINT_ADAPTER_IDLE_TIMEOUT_SECS", "4"),
            ("AH_ACCESS_POINT_SESSION_IDLE_TIMEOUT_SECS", "1"),
        ])
        .await;
    let (first_client, first_session) = Client::open_session(&uds).await;
    let adapter = world.latest_adapter().await;
    drop(first_client);
    let left = world.wait_for_stale_cleanup(&first_session).await;

    // Within the idle window, a session of the same account joins the
    // adapter and stays active past the moment the adapter would have been
    // retired.
    let (mut client, session) = Client::open_session(&uds).await;
    assert!(
        left.elapsed() < ADAPTER_IDLE,
        "the second session joined too late to test the window ({:?})",
        left.elapsed()
    );
    let adapters = world.adapters();
    assert_eq!(
        adapters.len(),
        2,
        "the stand-in records each session: {adapters:?}"
    );
    assert_eq!(
        adapters[1].pid, adapter.pid,
        "the session joined the pooled adapter"
    );
    let keep_until = left + ADAPTER_IDLE + RETIREMENT_BOUND + Duration::from_secs(1);
    while Instant::now() < keep_until {
        client.ping(&session).await;
        assert!(
            adapter_runs(adapter),
            "the adapter was retired while a session that joined it in the idle \
             window was active; log:\n{}",
            world.log_text()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    // Once that session leaves too, the adapter is retired after its own
    // idle window.
    drop(client);
    world.wait_for_stale_cleanup(&session).await;
    let bound = ADAPTER_IDLE + RETIREMENT_BOUND + KILLED_SLACK;
    assert!(
        wait_until_gone(adapter, bound).await.is_some(),
        "the adapter outlived the idle window after its last session left; log:\n{}",
        world.log_text()
    );
    signal(&server, libc::SIGTERM);
    let _ = tokio::time::timeout(STEP, server.wait()).await;
}

/// The PID the server's PID file names, once it names one.
fn pid_file_pid(path: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_hot_upgrade_retires_the_predecessors_adapters_and_the_successor_serves_new_ones() {
    let world = World::new();
    let _leftovers = Leftovers(&world);
    let (mut predecessor, uds) = world.start_server().await;
    let predecessor_pid = predecessor.id().expect("the predecessor runs");
    let pid_file = world.server_pid_file();
    let deadline = Instant::now() + STEP;
    while pid_file_pid(&pid_file) != Some(predecessor_pid) {
        assert!(
            Instant::now() < deadline,
            "the predecessor never published its PID file"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (old_client, _session) = Client::open_session(&uds).await;
    let old_adapter = world.latest_adapter().await;
    assert!(adapter_runs(old_adapter), "the predecessor's adapter runs");

    // The successor asks the predecessor to drain (SIGTERM) and takes over
    // its sockets and PID file. No adapter is handed over: the
    // predecessor's are retired before it exits.
    let (mut successor, _) = world.spawn_server(Some(&pid_file));
    tokio::time::timeout(STEP, predecessor.wait())
        .await
        .expect("the predecessor drains and exits")
        .expect("reap the predecessor");
    assert!(
        wait_until_gone(old_adapter, AFTER_EXIT_SLACK).await.is_some(),
        "the predecessor's adapter outlived the hand-over; log:\n{}",
        world.log_text()
    );
    assert!(
        world.saw_end_of_input(old_adapter.pid),
        "the predecessor retired its adapter without closing its input first"
    );
    drop(old_client);

    let successor_pid = successor.id().expect("the successor runs");
    let deadline = Instant::now() + STEP;
    while pid_file_pid(&pid_file) != Some(successor_pid) {
        if let Some(status) = successor.try_wait().expect("probe the successor") {
            panic!(
                "the successor exited with {status}; log:\n{}",
                world.log_text()
            );
        }
        assert!(
            Instant::now() < deadline,
            "the successor never took over the PID file; log:\n{}",
            world.log_text()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The successor serves a new session with an adapter of its own.
    let (new_client, _session) = Client::open_session(&uds).await;
    let new_adapter = world.latest_adapter().await;
    assert_ne!(
        new_adapter.pid, old_adapter.pid,
        "a fresh adapter serves the successor"
    );
    assert!(adapter_runs(new_adapter), "the successor's adapter runs");

    let stopped = Instant::now();
    signal(&successor, libc::SIGTERM);
    tokio::time::timeout(STEP, successor.wait())
        .await
        .expect("the successor exits after SIGTERM")
        .expect("reap the successor");
    let stop_took = stopped.elapsed();
    assert!(
        wait_until_gone(new_adapter, AFTER_EXIT_SLACK).await.is_some(),
        "the successor's adapter outlived it"
    );
    world.assert_retired_in_order(new_adapter, stop_took);
    drop(new_client);
}
