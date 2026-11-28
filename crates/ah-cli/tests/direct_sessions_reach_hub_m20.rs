// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Self-Hosted-Fleet M20: a session launched directly on a machine reaches the
//! servers that machine's daemon is connected to
//! (`specs/Auto-Daemonization.md` AD-AREQ1 to AD-AREQ5; § Daemon as local
//! proxy items 1, 5 and 6; § AHR streaming upstream).
//!
//! Nothing below the agent is faked. The hub is a real single-user
//! `ah server start` process (`common/oss_hub_harness.rs`). The launching
//! machine runs a real `ah claude --detach` with the real per-user daemon it
//! auto-spawns, whose catalog names the hub through `ah servers add
//! --api-key-file` — no `ah login`. The agent is a deterministic shell script
//! behind the production `AH_CLAUDE_BINARY` override: it prints a marker, then
//! writes down every line its terminal delivers to it until it reads `QUIT`.
//! "Another machine" is a second `AH_HOME` with its own catalog entry for the
//! hub, which reads the session only through `--server`.
//!
//! Every test writes one log under `target/test-logs/ah-cli/<suite>/` and
//! names it (with its size) on failure.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_core::task_manager_wire::TaskManagerMessage;
use anyhow::{Context, Result, bail, ensure};
use futures::{SinkExt, StreamExt};
use oss_hub_harness::{ChildGuard, Hub, TestLog, ah_bin};
use ssz::{Decode, Encode};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const SUITE: &str = "direct-sessions-reach-hub-m20";

/// What the agent prints first, so an attachment has something to replay.
const READY_MARKER: &str = "direct-session-ready-5d2a";

/// A launch stands up a recorder and a daemon; the hub's first start runs its
/// migrations. Generous for a loaded host; every wait polls.
const DEADLINE: Duration = Duration::from_secs(180);

fn git(dir: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .reliable_output()
        .with_context(|| format!("spawn git {args:?}"))?;
    ensure!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// The fake agent's stand-in for Claude Code's own transcript: given
/// `--fixture-transcript-model <model>` (after `--`), it writes a user record
/// and one assistant record of that model where Claude Code keeps the session
/// (`$CLAUDE_CONFIG_DIR`, else `$HOME/.claude`, `projects/<cwd slug>/<id>.jsonl`),
/// under the `--session-id` it was given, or the `--resume` id it continues
/// (appending to that session's transcript, as Claude Code does), else an id
/// of its own, stamped now (a recorder takes only a transcript begun after its
/// launch, or the one the launch resumes). It writes
/// them a moment after it starts, as Claude Code does once its first turn
/// has been answered. Given `--fixture-transcript-monitor <task id>` too, the
/// answer then starts a Monitor: the call and its result, in the shape
/// Claude Code 2.1.312 writes (`toolUseResult` `{taskId, timeoutMs,
/// persistent}`).
const FIXTURE_TRANSCRIPT: &str = r#"sid=; tmodel=; tmon=; prev=
for a in "$@"; do case "$prev" in --session-id|--resume) sid=$a ;; --fixture-transcript-model) tmodel=$a ;; --fixture-transcript-monitor) tmon=$a ;; esac; prev=$a; done
if [ -n "$tmodel" ]; then (
sleep 3
[ -n "$sid" ] || sid=$(cat /proc/sys/kernel/random/uuid)
cwd=$(pwd -P)
now=$(date -u +%Y-%m-%dT%H:%M:%S.000Z)
dir="${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/$(printf '%s' "$cwd" | sed 's/[^A-Za-z0-9]/-/g')"
mkdir -p "$dir"
printf '{"parentUuid":null,"isSidechain":false,"userType":"external","cwd":"%s","sessionId":"%s","version":"1.2.3","type":"user","message":{"role":"user","content":"hello"},"uuid":"00000000-0000-4000-8000-0000000000a1","timestamp":"%s"}\n' "$cwd" "$sid" "$now" >> "$dir/$sid.jsonl"
printf '{"parentUuid":"00000000-0000-4000-8000-0000000000a1","isSidechain":false,"userType":"external","cwd":"%s","sessionId":"%s","version":"1.2.3","type":"assistant","message":{"role":"assistant","model":"%s","content":[{"type":"text","text":"hi"}],"id":"msg_1","type":"message"},"uuid":"00000000-0000-4000-8000-0000000000a2","timestamp":"%s"}\n' "$cwd" "$sid" "$tmodel" "$now" >> "$dir/$sid.jsonl"
if [ -n "$tmon" ]; then
printf '{"parentUuid":"00000000-0000-4000-8000-0000000000a2","isSidechain":false,"userType":"external","cwd":"%s","sessionId":"%s","version":"1.2.3","type":"assistant","message":{"role":"assistant","model":"%s","content":[{"type":"tool_use","id":"toolu_m20_monitor","name":"Monitor","input":{"command":"tail -f build.log","description":"build"}}],"id":"msg_2","type":"message"},"uuid":"00000000-0000-4000-8000-0000000000a3","timestamp":"%s"}\n' "$cwd" "$sid" "$tmodel" "$now" >> "$dir/$sid.jsonl"
printf '{"parentUuid":"00000000-0000-4000-8000-0000000000a3","isSidechain":false,"userType":"external","cwd":"%s","sessionId":"%s","version":"1.2.3","type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_m20_monitor","content":"Monitor started"}]},"toolUseResult":{"taskId":"%s","timeoutMs":3600000,"persistent":false},"uuid":"00000000-0000-4000-8000-0000000000a4","timestamp":"%s"}\n' "$cwd" "$sid" "$tmon" "$now" >> "$dir/$sid.jsonl"
fi
) & fi
"#;

/// One machine running `ah`: its home, its daemon identity and (for the
/// launching machine) a working copy and the fake agent.
struct Machine {
    root: PathBuf,
    ah_home: PathBuf,
    work: PathBuf,
    bin: PathBuf,
    runtime: PathBuf,
    sockets: PathBuf,
    session_ids: PathBuf,
    received: PathBuf,
    log: PathBuf,
    /// Extra environment for every `ah` this machine runs, its daemon included.
    env: Vec<(String, String)>,
}

impl Machine {
    /// A machine under `root/<label>` (kept short: socket paths are bounded).
    fn new(root: &Path, label: &str, log: &mut TestLog) -> Result<Self> {
        let base = root.join(label);
        let machine = Self {
            ah_home: base.join("h"),
            work: base.join("w"),
            bin: base.join("b"),
            runtime: base.join("r"),
            sockets: base.join("s"),
            session_ids: base.join("ids"),
            received: base.join("received"),
            log: log.process_log(&format!("{label}-ah")),
            env: Vec::new(),
            root: base,
        };
        for dir in [
            &machine.ah_home,
            &machine.work,
            &machine.bin,
            &machine.runtime,
            &machine.sockets,
        ] {
            std::fs::create_dir_all(dir)?;
        }
        git(&machine.work, &["init", "-q", "-b", "main"])?;
        git(
            &machine.work,
            &["config", "user.email", "fixture@test.invalid"],
        )?;
        git(&machine.work, &["config", "user.name", "Fixture"])?;
        git(&machine.work, &["config", "commit.gpgsign", "false"])?;
        std::fs::write(machine.work.join("subject.txt"), "base\n")?;
        git(&machine.work, &["add", "-A"])?;
        git(&machine.work, &["commit", "-qm", "base"])?;
        let agent = machine.bin.join("claude");
        std::fs::write(
            &agent,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac\n\
                 {transcript}\
                 printf '%s\\n' \"$AH_SESSION_ID\" >> {ids}\n\
                 ( sleep 300; kill $$ 2>/dev/null ) &\n\
                 i=0; while [ $i -lt 20 ]; do printf '%s %s\\n' {marker} $i; i=$((i+1)); done\n\
                 while IFS= read -r line; do\n\
                 printf '%s\\n' \"$line\" >> {received}\n\
                 printf 'agent-got:%s\\n' \"$line\"\n\
                 [ \"$line\" = QUIT ] && exit 0\n\
                 done\n",
                ids = machine.session_ids.display(),
                transcript = FIXTURE_TRANSCRIPT,
                marker = READY_MARKER,
                received = machine.received.display(),
            ),
        )?;
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(machine)
    }

    fn ah(&self, cwd: &Path) -> Command {
        // Bounded, so a hung command fails the test with its log instead of
        // hanging it.
        let mut command = Command::new("timeout");
        command.arg("120").arg(ah_bin());
        command
            .current_dir(cwd)
            .stdin(Stdio::null())
            .env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("AH_HOME", &self.ah_home)
            .env("AH_CLAUDE_BINARY", self.bin.join("claude"))
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_LOG_FILE", &self.log)
            .env("RUST_LOG", "info,ah_server=debug")
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("AH_SOCKET_DIR", &self.sockets)
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.sqlite"))
            .env("AH_DAEMON_PID_FILE", self.ah_home.join("server.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", self.ah_home.join("daemon.sock"))
            // The name this machine reports for itself, through the production
            // override (`ah_device_id::DEVICE_NAME_ENV`), so the host name a
            // hub records is this test's and not the build machine's.
            .env("AH_DEVICE_NAME", self.device_name())
            // Each machine here has its own `AH_HOME`, `AH_SOCKET_DIR` and
            // device id, so by the production rule its daemon is not the
            // primary one and holds no reverse stream. Mark it primary: the
            // hub reaches each machine's sessions only through that stream.
            .env(ah_server::direct_upstream::TEST_DAEMON_IS_PRIMARY_ENV, "1")
            .env_remove("AH_SERVERS_CONFIG")
            .env_remove("AH_API_KEY")
            .env_remove("AH_API_KEY_FILE")
            .env_remove("AH_REST_TOKEN")
            .env_remove("AH_REST_BEARER")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_RECORDINGS_DIR")
            .env_remove("AH_RECORD_OUT_FILE")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_API_BASE_URL")
            .env_remove("IN_AGENT_SHELL")
            // A test run from inside an agent session inherits that session's
            // `ah` and its daemon-spawn channel: the recorder would re-exec the
            // installed `ah` for the agent, and a daemon would be started for
            // the outer session instead of this machine's.
            .env_remove("AH_BIN")
            .env_remove("AH_DAEMON_SPAWN_PID_FILE")
            .env_remove("AH_DAEMON_SPAWN_SOCKET")
            .env_remove("AH_DAEMON_SPAWN_OWNER_PID");
        command.envs(self.env.iter().map(|(name, value)| (name, value)));
        command
    }

    /// The device name this machine reports (`AH_DEVICE_NAME`): `m20-<label>`.
    fn device_name(&self) -> String {
        format!(
            "m20-{}",
            self.root.file_name().map(|name| name.to_string_lossy()).unwrap_or_default()
        )
    }

    fn run(&self, args: &[&str], log: &mut TestLog) -> Result<Output> {
        let output = self
            .ah(&self.work)
            .args(args)
            .reliable_output()
            .with_context(|| format!("run ah {args:?}"))?;
        log.record(format!(
            "ah {args:?}: {}\nstdout={}\nstderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        Ok(output)
    }

    /// `ah servers add <name> <url> --api-key-file`: the catalog entry the
    /// daemon's upstream (and `--server`) authenticate with.
    fn add_server(&self, name: &str, hub: &Hub, log: &mut TestLog) -> Result<()> {
        let key_file = self.root.join(format!("{name}.apikey"));
        std::fs::write(&key_file, format!("{}\n", hub.api_key))?;
        let output = self.run(
            &[
                "servers",
                "add",
                name,
                &hub.rest_base(),
                "--api-key-file",
                &key_file.to_string_lossy(),
            ],
            log,
        )?;
        ensure!(
            output.status.success(),
            "ah servers add failed; {}",
            log.context()
        );
        Ok(())
    }

    /// `ah claude --detach`: a direct launch, from this machine's terminal
    /// session, of the fake agent in the working copy.
    fn launch_detached(&self, log: &mut TestLog) -> Result<(String, Duration)> {
        self.launch_detached_with(&[], log)
    }

    /// [`Self::launch_detached`] with `extra` launcher flags.
    fn launch_detached_with(
        &self,
        extra: &[&str],
        log: &mut TestLog,
    ) -> Result<(String, Duration)> {
        let started = Instant::now();
        let work = self.work.to_string_lossy().to_string();
        let mut args = vec![
            "claude",
            "--detach",
            "--no-viewer",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--cwd",
            &work,
        ];
        args.extend_from_slice(extra);
        // Ids an earlier launch on this machine left, so the one returned is
        // this launch's.
        let previous = std::fs::read_to_string(&self.session_ids).unwrap_or_default();
        let output = self.run(&args, log)?;
        let took = started.elapsed();
        ensure!(
            output.status.success(),
            "ah claude --detach failed; {}",
            log.context()
        );
        let id = self.wait_for_session_id(&previous, log)?;
        log.record(format!("launched {id} in {took:?}"));
        Ok((id, took))
    }

    /// `ah claude <extra>` in the foreground, its terminal a pseudo-terminal
    /// this test holds: the owner's own terminal on the session's machine.
    fn launch_in_terminal(&self, extra: &[&str], log: &mut TestLog) -> Result<ForegroundLaunch> {
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        let pty = native_pty_system()
            .openpty(PtySize {
                rows: 40,
                cols: 120,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("open a pseudo-terminal")?;
        let mut builder = CommandBuilder::new(ah_bin());
        builder.cwd(&self.work);
        // The environment `ah` gets everywhere else in this suite.
        for (name, value) in self.ah(&self.work).get_envs() {
            match value {
                Some(value) => builder.env(name, value),
                None => builder.env_remove(name),
            }
        }
        let previous = std::fs::read_to_string(&self.session_ids).unwrap_or_default();
        builder.env_remove("TMUX");
        builder.args(["claude", "--no-viewer", "--cwd"]);
        builder.arg(&self.work);
        builder.args(extra);
        log.record(format!(
            "launching in a terminal: {:?}",
            builder.as_unix_command_line()
        ));
        let child = pty.slave.spawn_command(builder).context("spawn ah claude")?;
        drop(pty.slave);
        let mut reader = pty.master.try_clone_reader()?;
        let writer = pty.master.take_writer()?;
        let screen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        {
            let screen = screen.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = std::io::Read::read(&mut reader, &mut buf) {
                    if n == 0 {
                        break;
                    }
                    screen.lock().unwrap().extend_from_slice(&buf[..n]);
                }
            });
        }
        let mut launch = ForegroundLaunch {
            child,
            writer,
            screen,
            _master: pty.master,
            session_id: String::new(),
        };
        launch.session_id = self.wait_for_session_id(&previous, log)?;
        log.record(format!("launched {} in a terminal", launch.session_id));
        Ok(launch)
    }

    /// The id of the session the fake agent last started as, once it is not
    /// one of the `previous` ids an earlier launch left.
    fn wait_for_session_id(&self, previous: &str, log: &mut TestLog) -> Result<String> {
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Some(id) = std::fs::read_to_string(&self.session_ids)
                .ok()
                .and_then(|text| text.lines().last().map(str::to_string))
                .filter(|id| !id.is_empty() && !previous.lines().any(|seen| seen == id))
            {
                return Ok(id);
            }
            ensure!(
                Instant::now() < deadline,
                "the agent never started; {}",
                log.context()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn wait_for_received(&self, needle: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let text = std::fs::read_to_string(&self.received).unwrap_or_default();
            if text.lines().any(|line| line.trim_end_matches('\r') == needle) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn daemon_pid(&self) -> Option<i32> {
        std::fs::read_to_string(self.ah_home.join("server.pid"))
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|pid| pid.get("pid").and_then(serde_json::Value::as_i64))
            .and_then(|pid| i32::try_from(pid).ok())
    }

    /// Stop this machine's daemon and wait for it to exit.
    fn stop_daemon(&self) {
        let Some(pid) = self.daemon_pid() else { return };
        // SAFETY: `kill` takes no pointers.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(20);
        // SAFETY: as above; signal 0 only probes.
        while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        // SAFETY: as above.
        if unsafe { libc::kill(pid, 0) } == 0 {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        let _ = std::fs::remove_file(self.ah_home.join("server.pid"));
    }
}

/// A foreground `ah claude`, the terminal it runs in and its session.
struct ForegroundLaunch {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    writer: Box<dyn std::io::Write + Send>,
    screen: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
    session_id: String,
}

impl ForegroundLaunch {
    /// Type a line at the session's own terminal.
    fn type_line(&mut self, line: &str) -> Result<()> {
        use std::io::Write as _;
        self.writer.write_all(format!("{line}\r").as_bytes())?;
        self.writer.flush()?;
        Ok(())
    }

    fn screen(&self) -> String {
        String::from_utf8_lossy(&self.screen.lock().unwrap()).into_owned()
    }
}

impl Drop for ForegroundLaunch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.stop_daemon();
        // The agent's own watchdog bounds its life; ask it to leave now.
        let _ = std::fs::remove_file(&self.session_ids);
    }
}

/// `GET` a hub path with the hub's API key; `None` for a non-success status.
async fn hub_get(hub: &Hub, path: &str) -> Option<serde_json::Value> {
    let response = reqwest::Client::new()
        .get(format!("{}{path}", hub.rest_base()))
        .header("Authorization", format!("ApiKey {}", hub.api_key))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json().await.ok()
}

async fn wait_for_hub(
    hub: &Hub,
    path: &str,
    what: &str,
    timeout: Duration,
    log: &mut TestLog,
    accept: impl Fn(&serde_json::Value) -> bool,
) -> Result<serde_json::Value> {
    let deadline = Instant::now() + timeout;
    let mut last = None;
    while Instant::now() < deadline {
        if let Some(body) = hub_get(hub, path).await {
            if accept(&body) {
                log.record(format!("{what}: {body}"));
                return Ok(body);
            }
            last = Some(body);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!(
        "timed out waiting for {what}; last {last:?}; {}",
        log.context()
    )
}

fn is_terminal(status: &str) -> bool {
    matches!(
        status,
        "stopped" | "completed" | "failed" | "cancelled" | "finished" | "reclaimed"
    )
}

/// The one `<session>/events.ahr` under `root`.
fn find_events_ahr(root: &Path, session_id: &str) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name == session_id)
                    && path.join("events.ahr").is_file()
                {
                    return Some(path.join("events.ahr"));
                }
                stack.push(path);
            }
        }
    }
    None
}

/// The events of a recording, as JSON. `upstream` maps each through what a
/// server is sent of it (`ah_server::direct_upstream::upstream_event`: no
/// working directory, no prompt), for the machine's own copy.
fn events_of(path: &Path, upstream: bool) -> Result<Vec<String>> {
    Ok(ah_rest_server::ahr_events::reconstruct_session_events(path)
        .with_context(|| format!("read {}", path.display()))?
        .into_iter()
        .map(|event| {
            let event = if upstream {
                ah_server::direct_upstream::upstream_event(event)
            } else {
                event
            };
            serde_json::to_string(&event).unwrap_or_default()
        })
        .collect())
}

/// The hub's copy of the session's events equals the machine's own, event for
/// event: nothing lost, nothing repeated, nothing out of order.
async fn assert_hub_recording_equals_local(
    hub: &Hub,
    machine: &Machine,
    session_id: &str,
    log: &mut TestLog,
) -> Result<()> {
    let local = find_events_ahr(&machine.root, session_id)
        .with_context(|| format!("the machine's events.ahr; {}", log.context()))?;
    let deadline = Instant::now() + DEADLINE;
    loop {
        let local_events = events_of(&local, true)?;
        let remote_events = match find_events_ahr(&hub.ah_home, session_id) {
            Some(path) => events_of(&path, false)?,
            None => Vec::new(),
        };
        if !local_events.is_empty() && local_events == remote_events {
            log.record(format!("recordings equal: {} events", local_events.len()));
            let work = machine.work.to_string_lossy().to_string();
            ensure!(
                !remote_events.iter().any(|event| event.contains(&work)),
                "the hub's recording must not carry the session's working directory; {}",
                log.context()
            );
            return Ok(());
        }
        if Instant::now() >= deadline {
            log.record(format!("local events: {local_events:#?}"));
            log.record(format!("hub events: {remote_events:#?}"));
            bail!(
                "the hub's recording differs from the local one ({} vs {} events); {}",
                remote_events.len(),
                local_events.len(),
                log.context()
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn frame(msg: &TaskManagerMessage) -> Vec<u8> {
    let body = msg.as_ssz_bytes();
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn unframe(bytes: &[u8]) -> Option<TaskManagerMessage> {
    let len = u32::from_le_bytes(bytes.get(0..4)?.try_into().ok()?) as usize;
    TaskManagerMessage::from_ssz_bytes(bytes.get(4..4 + len)?).ok()
}

type HubTerminal =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Open the hub's terminal WebSocket of `session_id` (binary framing).
async fn open_hub_terminal(hub: &Hub, session_id: &str, mode: &str) -> Result<HubTerminal> {
    let url = format!(
        "ws://127.0.0.1:{}/api/v1/sessions/{session_id}/terminal?framing=binary&mode={mode}",
        hub.rest_port
    );
    let mut request = url.into_client_request()?;
    request
        .headers_mut()
        .insert("Authorization", format!("ApiKey {}", hub.api_key).parse()?);
    let (socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .context("open the hub's terminal WebSocket")?;
    Ok(socket)
}

/// Read terminal frames until `needle` was painted or `timeout` passed.
async fn read_terminal_until(socket: &mut HubTerminal, needle: &str, timeout: Duration) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut painted = Vec::new();
    while tokio::time::Instant::now() < deadline {
        let next = tokio::time::timeout_at(deadline, socket.next()).await;
        let Ok(Some(Ok(WsMessage::Binary(bytes)))) = next else {
            if matches!(next, Ok(Some(Ok(_)))) {
                continue;
            }
            break;
        };
        if let Some(TaskManagerMessage::PtyData(data)) = unframe(&bytes) {
            painted.extend_from_slice(&data);
            if String::from_utf8_lossy(&painted).contains(needle) {
                break;
            }
        }
    }
    String::from_utf8_lossy(&painted).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The direct launch is listed, shown, logged, diffed and attached to through
/// the hub from another machine, typed into through it, and its recording on
/// the hub is the machine's own (AD-AREQ1). The hub refuses the session to any
/// other origin.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_launch_is_listed_shown_logged_diffed_and_attached_through_the_hub() -> Result<()> {
    let mut log = TestLog::create(SUITE, "listed_shown_logged_diffed_attached")?;
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let hub = Hub::new(tmp.path().join("hub"), "m20")?;
    let mut hub_process = hub.start(&[], &mut log, "hub").await?;

    let host = Machine::new(tmp.path(), "host", &mut log)?;
    host.add_server("hub", &hub, &mut log)?;
    let other = Machine::new(tmp.path(), "other", &mut log)?;
    other.add_server("hub", &hub, &mut log)?;

    let (session_id, _) = host.launch_detached(&mut log)?;

    // Registered with the hub by the host's daemon, attributed to nothing but
    // its agent and status: no working directory.
    let path = format!("/api/v1/sessions/{session_id}");
    let shown = wait_for_hub(
        &hub,
        &path,
        "the hub knows the session",
        DEADLINE,
        &mut log,
        |_| true,
    )
    .await?;
    let work = host.work.to_string_lossy().to_string();
    ensure!(
        !shown.to_string().contains(&work),
        "the hub must not learn the session's working directory: {shown}"
    );

    // From the other machine: list and show through --server.
    let listed = other.run(&["--json", "session", "list", "--server", "hub"], &mut log)?;
    ensure!(
        listed.status.success() && stdout(&listed).contains(&session_id),
        "ah session list --server hub must list the direct launch; {}",
        log.context()
    );
    let show = other.run(
        &["--json", "session", "show", &session_id, "--server", "hub"],
        &mut log,
    )?;
    ensure!(
        show.status.success() && stdout(&show).contains(&session_id),
        "ah session show --server hub must show it; {}",
        log.context()
    );

    // Diff: the hub asks the host's daemon over its reverse stream.
    std::fs::write(host.work.join("subject.txt"), "base\nchanged-on-the-host\n")?;
    let diff_deadline = Instant::now() + Duration::from_secs(60);
    let diff = loop {
        let diff = other.run(
            &["session", "diff", &session_id, "--server", "hub"],
            &mut log,
        )?;
        if diff.status.success() && stdout(&diff).contains("changed-on-the-host") {
            break diff;
        }
        ensure!(
            Instant::now() < diff_deadline,
            "ah session diff --server hub must show the host's change; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    ensure!(stdout(&diff).contains("subject.txt"));

    // Attach through the hub: the screen is replayed, and input reaches the
    // agent on the host.
    let attach_deadline = Instant::now() + Duration::from_secs(60);
    let (mut terminal, painted) = loop {
        match open_hub_terminal(&hub, &session_id, "rw").await {
            Ok(mut terminal) => {
                let painted =
                    read_terminal_until(&mut terminal, READY_MARKER, Duration::from_secs(15)).await;
                if painted.contains(READY_MARKER) {
                    break (terminal, painted);
                }
                log.record(format!("attach painted: {painted:?}"));
            }
            Err(err) => log.record(format!("attach failed: {err:#}")),
        }
        ensure!(
            Instant::now() < attach_deadline,
            "attaching through the hub must replay the agent's screen; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    log.record(format!("painted through the hub: {} bytes", painted.len()));

    // Logs of the running session, an interactive agent that writes no log
    // entry of its own: its terminal output, on the host and through the hub
    // (asked of the host over its reverse stream).
    assert_logs_show_the_screen(&host, &session_id, None, &mut log)?;
    assert_logs_show_the_screen(&other, &session_id, Some("hub"), &mut log)?;

    let typed = "typed-through-the-hub";
    terminal
        .send(WsMessage::Binary(frame(&TaskManagerMessage::InjectInput(
            format!("{typed}\r").into_bytes(),
        ))))
        .await?;
    ensure!(
        host.wait_for_received(typed, Duration::from_secs(30)),
        "keystrokes sent to the hub must reach the agent on the host; {}",
        log.context()
    );
    let echoed = read_terminal_until(
        &mut terminal,
        &format!("agent-got:{typed}"),
        Duration::from_secs(15),
    )
    .await;
    ensure!(
        echoed.contains(&format!("agent-got:{typed}")),
        "the agent's answer must be streamed back through the hub; got {echoed:?}; {}",
        log.context()
    );

    // A read-only attachment's input is dropped on the host.
    let mut watcher = open_hub_terminal(&hub, &session_id, "observer").await?;
    let _ = read_terminal_until(&mut watcher, READY_MARKER, Duration::from_secs(10)).await;
    watcher
        .send(WsMessage::Binary(frame(&TaskManagerMessage::InjectInput(
            b"typed-by-a-watcher\r".to_vec(),
        ))))
        .await?;
    ensure!(
        !host.wait_for_received("typed-by-a-watcher", Duration::from_secs(3)),
        "a read-only attachment must not type into the session; {}",
        log.context()
    );
    drop(watcher);

    // Another origin may neither claim the session nor upload to it.
    let client = reqwest::Client::new();
    let claim = client
        .put(format!(
            "{}/api/v1/sessions/{session_id}/direct",
            hub.rest_base()
        ))
        .header("Authorization", format!("ApiKey {}", hub.api_key))
        .header("X-AH-Device-Id", "another-device")
        .json(&serde_json::json!({"status": "running"}))
        .send()
        .await?;
    ensure!(
        claim.status() == reqwest::StatusCode::CONFLICT,
        "another origin's registration must be refused: {}",
        claim.status()
    );
    for device in [None, Some("another-device")] {
        let mut append = client
            .post(format!(
                "{}/api/v1/sessions/{session_id}/recording/append",
                hub.rest_base()
            ))
            .header("Authorization", format!("ApiKey {}", hub.api_key))
            .header("Content-Type", "application/vnd.ah.ahr-frames")
            .header("X-AH-Last-Event-Seq", "999")
            .body(Vec::<u8>::new());
        if let Some(device) = device {
            append = append.header("X-AH-Device-Id", device);
        }
        let status = append.send().await?.status();
        ensure!(
            status == reqwest::StatusCode::FORBIDDEN,
            "an upload from {device:?} must be refused: {status}"
        );
    }

    // End the session through the hub; the hub learns how it ended, its logs
    // (asked of the host) still show its screen, and its recording there is the
    // host's own.
    terminal
        .send(WsMessage::Binary(frame(&TaskManagerMessage::InjectInput(
            b"QUIT\r".to_vec(),
        ))))
        .await?;
    wait_for_hub(
        &hub,
        &path,
        "the hub learns the session ended",
        DEADLINE,
        &mut log,
        |body| body["status"].as_str().is_some_and(is_terminal),
    )
    .await?;
    let logs = other.run(
        &["--json", "session", "logs", &session_id, "--server", "hub"],
        &mut log,
    )?;
    let logs_body: serde_json::Value = serde_json::from_slice(&logs.stdout).unwrap_or_default();
    ensure!(
        logs.status.success()
            && logs_body["items"].as_array().is_some_and(|items| {
                items.iter().any(|item| {
                    item["message"].as_str().is_some_and(|message| message.contains(READY_MARKER))
                })
            }),
        "ah session logs --server hub must return the ended session's terminal output, not only \
         its exit line; {}",
        log.context()
    );
    assert_hub_recording_equals_local(&hub, &host, &session_id, &mut log).await?;
    log.record(format!(
        "PTY data records in the host's events.ahr (what is uploaded): {}",
        find_events_ahr(&host.root, &session_id).map_or(0, |path| pty_data_records(&path))
    ));

    // With the host's daemon gone, the hub still lists the session; its logs
    // fail as unreachable instead of printing nothing with success.
    host.stop_daemon();
    let listed = other.run(&["--json", "session", "list", "--server", "hub"], &mut log)?;
    ensure!(stdout(&listed).contains(&session_id), "{}", log.context());
    let offline = other.run(
        &["session", "logs", &session_id, "--server", "hub"],
        &mut log,
    )?;
    let said = format!(
        "{}{}",
        stdout(&offline),
        String::from_utf8_lossy(&offline.stderr)
    );
    ensure!(
        !offline.status.success() && said.contains("503"),
        "ah session logs --server hub must fail, saying the session's machine cannot be reached, \
         while it is offline; {}",
        log.context()
    );
    hub_process.stop();
    Ok(())
}

/// Bytes no text encoding round-trips: a NUL, a lone continuation byte and an
/// invalid UTF-8 lead, so the content endpoint must carry them verbatim.
const BINARY_CONTENT: &[u8] = b"\x00\x01\xff\xfe\x80binary-on-the-host\xc3\x28\n";

/// `GET` a hub path with the hub's API key: its status and raw body.
async fn hub_get_raw(hub: &Hub, path: &str) -> Result<(reqwest::StatusCode, Vec<u8>)> {
    let response = reqwest::Client::new()
        .get(format!("{}{path}", hub.rest_base()))
        .header("Authorization", format!("ApiKey {}", hub.api_key))
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .with_context(|| format!("GET {path}"))?;
    Ok((response.status(), response.bytes().await?.to_vec()))
}

/// The direct launch's changed files, one file's content and one file's diff
/// are answered through the hub from another machine exactly as the host
/// answers them (`specs/CLI/session.md` § "ah session files/file/diff"; the
/// hub asks the host over its reverse stream, `specs/Auto-Daemonization.md`
/// § Daemon as local proxy item 6). The hub holds no Git launch baseline for
/// a workspace on another machine, so answering from its own store fails with
/// "no recorded Git launch baseline". With the host's daemon gone they fail
/// as unreachable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_launch_files_file_and_file_diff_are_answered_through_the_hub() -> Result<()> {
    let mut log = TestLog::create(SUITE, "files_file_and_file_diff")?;
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let hub = Hub::new(tmp.path().join("hub"), "m20f")?;
    let mut hub_process = hub.start(&[], &mut log, "hub").await?;

    let host = Machine::new(tmp.path(), "host", &mut log)?;
    host.add_server("hub", &hub, &mut log)?;
    let other = Machine::new(tmp.path(), "other", &mut log)?;
    other.add_server("hub", &hub, &mut log)?;

    let (session_id, _) = host.launch_detached(&mut log)?;
    wait_for_hub(
        &hub,
        &format!("/api/v1/sessions/{session_id}"),
        "the hub knows the session",
        DEADLINE,
        &mut log,
        |_| true,
    )
    .await?;

    std::fs::write(host.work.join("subject.txt"), "base\nchanged-on-the-host\n")?;
    std::fs::write(host.work.join("blob.bin"), BINARY_CONTENT)?;

    // The host lists the change itself; through the hub the list is the same.
    let local_args = ["session", "files", session_id.as_str()];
    let hub_args = ["session", "files", session_id.as_str(), "--server", "hub"];
    let deadline = Instant::now() + Duration::from_secs(90);
    let local_files = loop {
        let output = host.run(&local_args, &mut log)?;
        if output.status.success()
            && stdout(&output).contains("subject.txt")
            && stdout(&output).contains("blob.bin")
        {
            break stdout(&output);
        }
        ensure!(
            Instant::now() < deadline,
            "ah session files on the host must list its change; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let through_hub = other.run(&hub_args, &mut log)?;
    ensure!(
        through_hub.status.success() && stdout(&through_hub) == local_files,
        "ah session files --server hub must list what the host lists ({local_files:?}); {}",
        log.context()
    );

    // Filters reach the host: a path filter narrows the list to one file.
    let filtered = other.run(
        &[
            "session",
            "files",
            &session_id,
            "--path",
            "subject*",
            "--server",
            "hub",
        ],
        &mut log,
    )?;
    ensure!(
        filtered.status.success()
            && stdout(&filtered).contains("subject.txt")
            && !stdout(&filtered).contains("blob.bin"),
        "ah session files --path through the hub must apply the filter; {}",
        log.context()
    );

    // One file's content and one file's diff, through the hub.
    let content = other.run(
        &[
            "session",
            "file",
            &session_id,
            "subject.txt",
            "--server",
            "hub",
        ],
        &mut log,
    )?;
    ensure!(
        content.status.success() && stdout(&content) == "base\nchanged-on-the-host\n",
        "ah session file --server hub must print the host's file; {}",
        log.context()
    );
    let file_diff = other.run(
        &[
            "session",
            "diff",
            &session_id,
            "subject.txt",
            "--server",
            "hub",
        ],
        &mut log,
    )?;
    ensure!(
        file_diff.status.success() && stdout(&file_diff).contains("+changed-on-the-host"),
        "ah session diff <id> <path> --server hub must show the host's change; {}",
        log.context()
    );
    let files_json = other.run(
        &["--json", "session", "files", &session_id, "--server", "hub"],
        &mut log,
    )?;
    ensure!(files_json.status.success(), "{}", log.context());
    let (status, body) = hub_get_raw(
        &hub,
        &format!("/api/v1/sessions/{session_id}/files/subject.txt"),
    )
    .await?;
    log.record(format!(
        "file metadata through the hub: {status} {}",
        String::from_utf8_lossy(&body)
    ));
    ensure!(
        status.is_success() && String::from_utf8_lossy(&body).contains("\"modified\""),
        "the hub must answer one file's metadata from the host; {}",
        log.context()
    );

    // Raw content survives the trip byte for byte.
    let (status, body) = hub_get_raw(
        &hub,
        &format!("/api/v1/sessions/{session_id}/files/content/blob.bin"),
    )
    .await?;
    ensure!(
        status.is_success() && body == BINARY_CONTENT,
        "the hub must relay a binary file's bytes verbatim: {status}, {body:?}; {}",
        log.context()
    );

    // None of it told the hub where the workspace is.
    let work = host.work.to_string_lossy().to_string();
    ensure!(
        !stdout(&through_hub).contains(&work) && !stdout(&files_json).contains(&work),
        "the hub must not learn the session's working directory; {}",
        log.context()
    );

    // With the host's daemon gone, the hub cannot answer and says so.
    host.stop_daemon();
    let offline = other.run(&hub_args, &mut log)?;
    let said = format!(
        "{}{}",
        stdout(&offline),
        String::from_utf8_lossy(&offline.stderr)
    );
    ensure!(
        !offline.status.success() && said.contains("503"),
        "ah session files --server hub must fail as unreachable while the host is offline; {}",
        log.context()
    );
    end_sessions(&host, &hub, &[session_id.as_str()], &mut log).await?;
    hub_process.stop();
    Ok(())
}

/// How long the host's seam holds every live capture of the session's working
/// copy: longer than the hub waits for an answer (`DAEMON_ANSWER_TIMEOUT`,
/// 30 s), as the first capture of a 40,000-file working copy was.
const SLOW_CAPTURE: Duration = Duration::from_secs(35);

/// What `ah` prints while the session's changes are still being captured.
const STILL_CAPTURING: &str = "still being captured";

/// Run `ah args` on `machine` from a blocking thread: the command, its output
/// and how long it took.
fn run_timed(
    machine: &Machine,
    args: &[&str],
) -> std::thread::JoinHandle<Result<(Output, Duration)>> {
    let mut command = machine.ah(&machine.work);
    command.args(args);
    std::thread::spawn(move || {
        let started = Instant::now();
        let output = command.reliable_output().context("run ah")?;
        Ok((output, started.elapsed()))
    })
}

fn said(output: &Output) -> String {
    format!(
        "{}{}",
        stdout(output),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The first inspection of a direct session whose working copy takes longer
/// to capture than the hub waits (issue
/// `2026-10-31-ah-session-diff-of-a-large-working-copy-runs-out-the-hubs-30-second-wait-and-blames-the-host`;
/// `specs/CLI/session.md` § "ah session files/file/diff"). Through the hub,
/// `ah session diff` used to wait 30 s and fail `origin_no_answer`, and `ah
/// session files` on the host failed with a bare 500 after 5 s. Both now say,
/// within the host's answer deadline, that the changes are still being
/// captured; the capture keeps running, and a later diff through the hub
/// shows the change. The capture is held in progress by the host daemon's
/// `AH_TEST_INSPECTION_CAPTURE_DELAY_MS` seam; the answer deadline is the
/// production default.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_first_capture_says_so_through_the_hub_and_on_the_host() -> Result<()> {
    let mut log = TestLog::create(SUITE, "slow_first_capture")?;
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let hub = Hub::new(tmp.path().join("hub"), "m20c")?;
    let mut hub_process = hub.start(&[], &mut log, "hub").await?;

    let mut host = Machine::new(tmp.path(), "host", &mut log)?;
    host.env.push((
        "AH_TEST_INSPECTION_CAPTURE_DELAY_MS".to_string(),
        SLOW_CAPTURE.as_millis().to_string(),
    ));
    host.add_server("hub", &hub, &mut log)?;
    let other = Machine::new(tmp.path(), "other", &mut log)?;
    other.add_server("hub", &hub, &mut log)?;

    let (session_id, _) = host.launch_detached(&mut log)?;
    wait_for_hub(
        &hub,
        &format!("/api/v1/sessions/{session_id}"),
        "the hub knows the session",
        DEADLINE,
        &mut log,
        |_| true,
    )
    .await?;
    std::fs::write(host.work.join("subject.txt"), "base\nchanged-on-the-host\n")?;

    // The first inspection, from another machine through the hub, starts the
    // capture; the host's own `files` arrives while it runs.
    let through_hub = run_timed(&other, &["session", "diff", &session_id, "--server", "hub"]);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let on_host = run_timed(&host, &["session", "files", &session_id]);
    let (host_files, host_took) = on_host.join().expect("host files thread")?;
    log.record(format!(
        "host files during the capture, {host_took:?}: {}\n{}",
        host_files.status,
        said(&host_files)
    ));
    let (hub_diff, hub_took) = through_hub.join().expect("hub diff thread")?;
    log.record(format!(
        "diff through the hub during the capture, {hub_took:?}: {}\n{}",
        hub_diff.status,
        said(&hub_diff)
    ));

    ensure!(
        !host_files.status.success()
            && said(&host_files).contains(STILL_CAPTURING)
            && !said(&host_files).contains("Internal Server Error"),
        "ah session files on the host during the capture must say the changes are still being \
         captured, not fail with an internal error; {}",
        log.context()
    );
    ensure!(
        !hub_diff.status.success()
            && said(&hub_diff).contains(STILL_CAPTURING)
            && !said(&hub_diff).contains("origin_no_answer"),
        "ah session diff --server hub during the capture must relay the host's answer, not \
         report that the machine did not answer; {}",
        log.context()
    );
    // The host's answer deadline (10 s by default) and the CLI's start-up,
    // with slack for a loaded host; well short of the hub's 30 s.
    ensure!(
        hub_took < Duration::from_secs(25) && host_took < Duration::from_secs(25),
        "both must answer within the host's answer deadline ({hub_took:?}, {host_took:?}); {}",
        log.context()
    );

    // The capture kept running; once it finishes the diff is there.
    let deadline = Instant::now() + SLOW_CAPTURE + Duration::from_secs(60);
    loop {
        let output = other.run(
            &["session", "diff", &session_id, "--server", "hub"],
            &mut log,
        )?;
        if output.status.success() {
            ensure!(
                stdout(&output).contains("+changed-on-the-host"),
                "the diff through the hub must show the host's change; {}",
                log.context()
            );
            break;
        }
        ensure!(
            said(&output).contains(STILL_CAPTURING) && Instant::now() < deadline,
            "ah session diff --server hub must succeed once the capture finished; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    end_sessions(&host, &hub, &[session_id.as_str()], &mut log).await?;
    hub_process.stop();
    Ok(())
}

/// `ah session logs <id>` (through `server` when named) prints the agent's
/// screen: the ready marker it painted, with success.
fn assert_logs_show_the_screen(
    machine: &Machine,
    session_id: &str,
    server: Option<&str>,
    log: &mut TestLog,
) -> Result<()> {
    let mut args = vec!["session", "logs", session_id];
    if let Some(server) = server {
        args.extend(["--server", server]);
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let output = machine.run(&args, log)?;
        if output.status.success() && stdout(&output).contains(READY_MARKER) {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "ah {args:?} must print the agent's terminal output; {}",
            log.context()
        );
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// How many PTY `Data` records an AHR file holds.
fn pty_data_records(path: &Path) -> usize {
    ah_recorder::AhrReader::new(path)
        .and_then(|mut reader| reader.read_all_records())
        .map(|records| {
            records
                .iter()
                .filter(|record| matches!(record, ah_recorder::format::Record::Data(_)))
                .count()
        })
        .unwrap_or(0)
}

/// A direct launch run in the foreground with filesystem snapshots disabled,
/// watched read-only through the hub from another machine
/// (`issues/2026-10-31-ah-session-participants-and-snapshots-print-nothing-for-an-attached-session-without-snapshots.org`):
/// `ah session participants`, on the host and through the hub, lists the
/// owner and both live attachments — the terminal it was launched from and
/// the watcher — and drops the watcher once it leaves; `ah session snapshots`
/// says on stderr that there are none because snapshots are disabled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn participants_and_snapshots_of_a_watched_session_without_snapshots() -> Result<()> {
    let mut log = TestLog::create(SUITE, "participants_and_snapshots")?;
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let hub = Hub::new(tmp.path().join("hub"), "m20p")?;
    let mut hub_process = hub.start(&[], &mut log, "hub").await?;

    let host = Machine::new(tmp.path(), "host", &mut log)?;
    host.add_server("hub", &hub, &mut log)?;
    let other = Machine::new(tmp.path(), "other", &mut log)?;
    other.add_server("hub", &hub, &mut log)?;

    let mut launch = host.launch_in_terminal(
        &[
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--home-isolation",
            "host",
        ],
        &mut log,
    )?;
    let session_id = launch.session_id.clone();
    wait_for_hub(
        &hub,
        &format!("/api/v1/sessions/{session_id}"),
        "the hub knows the session",
        DEADLINE,
        &mut log,
        |_| true,
    )
    .await?;

    // Watch it read-only through the hub.
    let attach_deadline = Instant::now() + Duration::from_secs(60);
    let watcher = loop {
        match open_hub_terminal(&hub, &session_id, "observer").await {
            Ok(mut watcher) => {
                let painted =
                    read_terminal_until(&mut watcher, READY_MARKER, Duration::from_secs(15)).await;
                if painted.contains(READY_MARKER) {
                    break watcher;
                }
                log.record(format!("attach painted: {painted:?}"));
            }
            Err(err) => log.record(format!("attach failed: {err:#}")),
        }
        ensure!(
            Instant::now() < attach_deadline,
            "watching through the hub must replay the agent's screen; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };

    let has_owner = |body: &serde_json::Value| {
        body["participants"]
            .as_array()
            .is_some_and(|entries| entries.iter().any(|entry| entry["kind"] == "owner"))
    };
    let has_attachment = |body: &serde_json::Value, role: &str, key: &str| {
        body["attachments"].as_array().is_some_and(|entries| {
            entries.iter().any(|entry| entry["role"] == role && entry[key] == true)
        })
    };
    for (machine, server) in [(&host, None), (&other, Some("hub"))] {
        let mut args = vec!["--json", "session", "participants", session_id.as_str()];
        if let Some(server) = server {
            args.extend(["--server", server]);
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let output = machine.run(&args, &mut log)?;
            let body: serde_json::Value =
                serde_json::from_slice(&output.stdout).unwrap_or_default();
            if output.status.success()
                && has_owner(&body)
                && has_attachment(&body, "driver", "launch_terminal")
                && has_attachment(&body, "viewer", "relayed")
            {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "ah {args:?} must list the owner, the terminal the session was launched from \
                 and the read-only attachment through the hub; {}",
                log.context()
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let text = machine.run(&args[1..], &mut log)?;
        ensure!(
            text.status.success()
                && stdout(&text).contains("Owner")
                && stdout(&text).contains("\tdriver\t")
                && stdout(&text).contains("\tviewer\t"),
            "ah {:?} must print the owner and both attachments; {}",
            &args[1..],
            log.context()
        );

        let mut args = vec!["session", "snapshots", session_id.as_str()];
        if let Some(server) = server {
            args.extend(["--server", server]);
        }
        let output = machine.run(&args, &mut log)?;
        ensure!(
            output.status.success()
                && stdout(&output).is_empty()
                && String::from_utf8_lossy(&output.stderr)
                    .contains("no snapshots: filesystem snapshots are disabled for this session"),
            "ah {args:?} must say on stderr that the session keeps no snapshots because they are \
             disabled; {}",
            log.context()
        );
    }

    // The watcher leaves: it is no longer listed.
    drop(watcher);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let output = host.run(
            &["--json", "session", "participants", &session_id],
            &mut log,
        )?;
        let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
        if output.status.success()
            && has_owner(&body)
            && !has_attachment(&body, "viewer", "relayed")
        {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "an attachment that left must not stay listed; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    launch.type_line("QUIT")?;
    log.record(format!("the session's terminal:\n{}", launch.screen()));
    drop(launch);
    hub_process.stop();
    Ok(())
}

/// End `session_ids` on `host` and stop its daemon once the hub has seen each
/// end. A session left running keeps its recorder, which starts the daemon
/// again after the test stops it, and the suite's daemon check then fails the
/// run ("outlived the tests that started them"). `QUIT` makes the stand-in
/// agent exit; asking for it starts the daemon if a test stopped it.
async fn end_sessions(
    host: &Machine,
    hub: &Hub,
    session_ids: &[&str],
    log: &mut TestLog,
) -> Result<()> {
    for id in session_ids {
        let output = host.run(&["session", "prompt", id, "QUIT"], log)?;
        ensure!(output.status.success(), "{}", log.context());
    }
    for id in session_ids {
        wait_for_hub(
            hub,
            &format!("/api/v1/sessions/{id}"),
            "the hub learns the session ended",
            DEADLINE,
            log,
            |body| body["status"].as_str().is_some_and(is_terminal),
        )
        .await?;
    }
    host.stop_daemon();
    Ok(())
}

/// How many lines the agent on `machine` received that are exactly `line`.
fn received_count(machine: &Machine, line: &str) -> usize {
    std::fs::read_to_string(&machine.received)
        .unwrap_or_default()
        .lines()
        .filter(|received| received.trim_end_matches('\r') == line)
        .count()
}

/// A prompt sent through the hub from another machine reaches a direct
/// session: the hub relays it down the origin's reverse stream (`prompt`
/// request) and the origin delivers it as its own `POST
/// /api/v1/sessions/{id}/prompt` would (specs/REST-Service/API.md § Send
/// Prompt to Existing Session, "A direct session"). A retry of the same
/// operation is answered from the origin's journal and not delivered again; the
/// same operation id with different text is refused, as it is locally.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_through_the_hub_reaches_a_direct_session_on_another_machine() -> Result<()> {
    let mut log = TestLog::create(SUITE, "prompt_through_the_hub")?;
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let hub = Hub::new(tmp.path().join("hub"), "m20q")?;
    let mut hub_process = hub.start(&[], &mut log, "hub").await?;

    let host = Machine::new(tmp.path(), "host", &mut log)?;
    host.add_server("hub", &hub, &mut log)?;
    let other = Machine::new(tmp.path(), "other", &mut log)?;
    other.add_server("hub", &hub, &mut log)?;

    let (session_id, _) = host.launch_detached(&mut log)?;
    wait_for_hub(
        &hub,
        &format!("/api/v1/sessions/{session_id}"),
        "the hub knows the session",
        DEADLINE,
        &mut log,
        |_| true,
    )
    .await?;

    // The origin's reverse stream may open a moment after the registration:
    // until it does the hub answers `503 origin_unreachable`, and the caller
    // retries the same operation, as the landing queue does.
    let message = "relayed-through-the-hub-7c41";
    let operation = "m20-relay-7c41";
    let prompt = [
        "--json",
        "session",
        "prompt",
        session_id.as_str(),
        "--server",
        "hub",
        "--message",
        message,
        "--operation-id",
        operation,
    ];
    let deadline = Instant::now() + Duration::from_secs(90);
    let first = loop {
        let output = other.run(&prompt, &mut log)?;
        if output.status.success() {
            break output;
        }
        ensure!(
            Instant::now() < deadline,
            "ah session prompt --server must deliver to a direct session on another machine; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let answered: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap_or_default();
    ensure!(
        answered["accepted"] == true && answered["operationId"] == operation,
        "the hub must relay the origin's acceptance of the operation, got {answered}; {}",
        log.context()
    );
    ensure!(
        host.wait_for_received(message, Duration::from_secs(30)),
        "the agent on the session's machine must receive the prompt sent through the hub; {}",
        log.context()
    );

    // The same operation again: the origin's journal answers, and the agent
    // does not get the message twice.
    let again = other.run(&prompt, &mut log)?;
    let replayed: serde_json::Value = serde_json::from_slice(&again.stdout).unwrap_or_default();
    ensure!(
        again.status.success() && replayed["operationId"] == operation,
        "a retry of the same operation must be answered with it, got {replayed}; {}",
        log.context()
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    ensure!(
        received_count(&host, message) == 1,
        "a retried operation must be delivered once; {}",
        log.context()
    );

    // The same operation id with other text is refused by the origin, and
    // the refusal is relayed.
    let changed = other.run(
        &[
            "session",
            "prompt",
            session_id.as_str(),
            "--server",
            "hub",
            "--message",
            "a-different-message-7c41",
            "--operation-id",
            operation,
        ],
        &mut log,
    )?;
    ensure!(
        !changed.status.success()
            && String::from_utf8_lossy(&changed.stderr).contains("reused with different input"),
        "reusing an operation id with other text must be refused through the hub; {}",
        log.context()
    );
    ensure!(
        !host.wait_for_received("a-different-message-7c41", Duration::from_secs(3)),
        "a refused prompt must not reach the agent; {}",
        log.context()
    );

    end_sessions(&host, &hub, &[session_id.as_str()], &mut log).await?;
    other.stop_daemon();
    hub_process.stop();
    Ok(())
}

/// Two hubs, the second down when the session starts: the launch neither
/// waits for nor fails on it (AD-AREQ4), the first hub has the session at once
/// (AD-AREQ5) and the second once it is up (AD-AREQ2). The first hub is then
/// killed in the middle of the session and restarted on the same database: its
/// recording ends up the host's own, with nothing lost or repeated
/// (AD-AREQ3).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_reach_every_hub_across_outages_and_restarts() -> Result<()> {
    let mut log = TestLog::create(SUITE, "outages_and_restarts")?;
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let hub_a = Hub::new(tmp.path().join("hub-a"), "m20a")?;
    let hub_b = Hub::new(tmp.path().join("hub-b"), "m20b")?;
    let mut a = hub_a.start(&[], &mut log, "hub-a first").await?;

    let host = Machine::new(tmp.path(), "host", &mut log)?;
    host.add_server("a", &hub_a, &mut log)?;
    host.add_server("b", &hub_b, &mut log)?;

    // B is down: the launch is unaffected.
    let (session_id, took) = host.launch_detached(&mut log)?;
    ensure!(
        took < Duration::from_secs(90),
        "a launch must not wait for a server that is down (took {took:?}); {}",
        log.context()
    );
    let path = format!("/api/v1/sessions/{session_id}");
    wait_for_hub(
        &hub_a,
        &path,
        "hub A has the session while B is down",
        DEADLINE,
        &mut log,
        |_| true,
    )
    .await?;
    ensure!(hub_get(&hub_b, &path).await.is_none());

    // B comes up and is paid what it is owed.
    let mut b = hub_b.start(&[], &mut log, "hub-b").await?;
    wait_for_hub(
        &hub_b,
        &path,
        "hub B has the session once up",
        DEADLINE,
        &mut log,
        |_| true,
    )
    .await?;

    // A dies mid-session; the session goes on producing events; A restarts
    // on the same database.
    a.stop();
    for i in 0..3 {
        let prompt = format!("while-a-is-down-{i}");
        let output = host.run(&["session", "prompt", &session_id, &prompt], &mut log)?;
        ensure!(
            output.status.success(),
            "local work goes on with A down; {}",
            log.context()
        );
        ensure!(
            host.wait_for_received(&prompt, Duration::from_secs(30)),
            "{}",
            log.context()
        );
    }
    let mut a = hub_a.start(&[], &mut log, "hub-a restarted").await?;
    let output = host.run(&["session", "prompt", &session_id, "QUIT"], &mut log)?;
    ensure!(output.status.success(), "{}", log.context());
    for hub in [&hub_a, &hub_b] {
        wait_for_hub(
            hub,
            &path,
            "the hub learns the session ended",
            DEADLINE,
            &mut log,
            |body| body["status"].as_str().is_some_and(is_terminal),
        )
        .await?;
        assert_hub_recording_equals_local(hub, &host, &session_id, &mut log).await?;
    }
    a.stop();
    b.stop();
    Ok(())
}

/// When each of `session_ids` was last registered with `hub`
/// (`direct_sessions.updated_at`, which every accepted registration sets), in
/// the order given. `None` for one the hub holds no row of.
async fn registered_at(hub: &Hub, session_ids: &[&str]) -> Result<Vec<Option<String>>> {
    use sqlx::Row as _;
    let pool = oss_hub_harness::server_db(&hub.db_path).await?;
    let mut times = Vec::new();
    for id in session_ids {
        let row = sqlx::query("SELECT updated_at FROM direct_sessions WHERE session_id = ?")
            .bind(*id)
            .fetch_optional(&pool)
            .await
            .with_context(|| format!("read the hub's registration of {id}"))?;
        times.push(row.map(|row| row.try_get::<String, _>("updated_at")).transpose()?);
    }
    pool.close().await;
    Ok(times)
}

/// A hub restart while direct sessions run stops none of them: the starting
/// hub leaves their rows `running` (it never marks them stale), each origin
/// registers its sessions again on its new connection, and the sessions go on
/// working through the hub until they end (operator decision of 2026-11-26,
/// specs/Auto-Daemonization.md § Foreground reconnection, "Adoption", step 1;
/// issue
/// `2026-11-27-a-hub-restart-interrupts-every-live-direct-session-until-its-origin-registers-it-again`).
///
/// Fails if the hub's start interrupts a direct session's row: the start then
/// logs `daemon_startup_session_marked_stale` for it, however soon its origin
/// registers it `running` again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hub_restart_stops_no_live_direct_session_and_each_is_registered_again() -> Result<()> {
    let mut log = TestLog::create(SUITE, "hub_restart_keeps_direct_sessions")?;
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let hub = Hub::new(tmp.path().join("hub"), "m20r")?;
    let mut hub_process = hub.start(&[], &mut log, "hub first").await?;
    let host = Machine::new(tmp.path(), "host", &mut log)?;
    host.add_server("hub", &hub, &mut log)?;

    let mut ids = Vec::new();
    for _ in 0..2 {
        let (id, _) = host.launch_detached(&mut log)?;
        wait_for_hub(
            &hub,
            &format!("/api/v1/sessions/{id}"),
            "the hub has the live session",
            DEADLINE,
            &mut log,
            |body| body["status"].as_str() == Some("running"),
        )
        .await?;
        ids.push(id);
    }
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let before = registered_at(&hub, &ids).await?;
    log.record(format!("registered before the restart: {before:?}"));

    hub_process.stop();
    let mut hub_process = hub.start(&[], &mut log, "hub restarted").await?;
    // The restarted hub's own log (`Hub::start_with_env` names it after the
    // phase's first two words).
    let stem = log
        .path()
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let restart_log = log.path().with_file_name(format!("{stem}-server-hub-restarted.log"));
    let started = std::fs::read_to_string(&restart_log)
        .with_context(|| format!("read {}", restart_log.display()))?;
    for id in &ids {
        let marked: Vec<&str> = started
            .lines()
            .filter(|line| {
                line.contains("daemon_startup_session_marked_stale") && line.contains(id)
            })
            .collect();
        ensure!(
            marked.is_empty(),
            "the hub's start interrupted the live direct session {id}: {marked:?}; {}",
            log.context()
        );
    }

    // Each origin registers its sessions again on the new connection.
    let deadline = Instant::now() + DEADLINE;
    loop {
        let now = registered_at(&hub, &ids).await?;
        if now.iter().zip(&before).all(|(now, before)| now.is_some() && now != before) {
            log.record(format!("registered again after the restart: {now:?}"));
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "not every live session was registered again after the hub restart: before {before:?}, now {now:?}; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    for id in &ids {
        let body = hub_get(&hub, &format!("/api/v1/sessions/{id}"))
            .await
            .with_context(|| format!("the restarted hub knows {id}; {}", log.context()))?;
        ensure!(
            body["status"].as_str() == Some("running")
                && body["ended_at"].is_null()
                && body["endedAt"].is_null(),
            "{id} reads running with no end on the restarted hub: {body}; {}",
            log.context()
        );
    }

    // They go on working, and the hub learns how they end.
    end_sessions(&host, &hub, &ids, &mut log).await?;
    hub_process.stop();
    Ok(())
}

/// A session that ran and ended while the hub was down, on a daemon that
/// then stopped, reaches the hub through the next daemon: what was owed is on
/// disk (AD-AREQ2, AD-AREQ3 across a daemon restart).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_owed_when_the_daemon_stopped_is_paid_by_the_next_daemon() -> Result<()> {
    let mut log = TestLog::create(SUITE, "owed_across_daemon_restart")?;
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let hub = Hub::new(tmp.path().join("hub"), "m20r")?;
    let host = Machine::new(tmp.path(), "host", &mut log)?;
    host.add_server("hub", &hub, &mut log)?;

    let (session_id, _) = host.launch_detached(&mut log)?;
    let output = host.run(&["session", "prompt", &session_id, "QUIT"], &mut log)?;
    ensure!(output.status.success(), "{}", log.context());
    // Wait for the session to end locally, then stop the daemon.
    let deadline = Instant::now() + DEADLINE;
    loop {
        let show = host.run(&["--json", "session", "show", &session_id], &mut log)?;
        let body: serde_json::Value = serde_json::from_slice(&show.stdout).unwrap_or_default();
        if body["status"].as_str().is_some_and(is_terminal) {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "the session never ended locally; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    host.stop_daemon();

    let mut hub_process = hub.start(&[], &mut log, "hub").await?;
    // Any `ah` command brings the daemon back.
    let output = host.run(&["session", "list"], &mut log)?;
    ensure!(output.status.success(), "{}", log.context());
    let path = format!("/api/v1/sessions/{session_id}");
    wait_for_hub(
        &hub,
        &path,
        "the next daemon pays what was owed",
        DEADLINE,
        &mut log,
        |body| body["status"].as_str().is_some_and(is_terminal),
    )
    .await?;
    assert_hub_recording_equals_local(&hub, &host, &session_id, &mut log).await?;
    hub_process.stop();
    Ok(())
}

/// The operator's label of the identified launch.
const DESCRIPTION: &str = "nightly flaky-test triage";

/// The model the identified launch names.
const MODEL: &str = "claude-m20-test-model";

/// The version the fake agent's `--version` reports.
const AGENT_VERSION: &str = "1.2.3";

/// What a hub must never present as a direct session's own: the placeholders
/// it used to fill the withheld fields with.
const PLACEHOLDERS: [&str; 3] = ["/tmp/workspace", "Unknown task", "in_place"];

/// The session `id` of a `session list --json` answer.
fn listed_item(listed: &serde_json::Value, id: &str) -> Option<serde_json::Value> {
    listed["items"]
        .as_array()
        .or_else(|| listed.as_array())?
        .iter()
        .find(|item| item["id"].as_str() == Some(id))
        .cloned()
}

/// `text` carries none of [`PLACEHOLDERS`] and not the session's working
/// directory.
fn ensure_no_placeholders(text: &str, work: &str, what: &str, log: &TestLog) -> Result<()> {
    for placeholder in PLACEHOLDERS {
        ensure!(
            !text.contains(placeholder),
            "{what} must not present the placeholder {placeholder:?} as the session's own: \
             {text}; {}",
            log.context()
        );
    }
    ensure!(
        !text.contains(work),
        "{what} must not carry the session's working directory: {text}; {}",
        log.context()
    );
    Ok(())
}

/// The hub's record of a direct launch identifies it, read from another
/// machine through `--server`: the host it runs on (as the host's daemon names
/// it), the agent's version and model, and the operator's `--description`, with
/// the withheld working directory, prompt and repository shown as withheld
/// rather than as placeholders (`specs/Auto-Daemonization.md` § Daemon as local
/// proxy item 6; `specs/REST-Service/API.md` `PUT /api/v1/sessions/{id}/direct`).
/// A launch with neither `--model` nor `--description` sends neither, and
/// `show` says the model was not reported instead of printing an empty one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_launch_is_identified_on_the_hub_by_host_agent_and_description() -> Result<()> {
    let mut log = TestLog::create(SUITE, "identified_on_the_hub")?;
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let hub = Hub::new(tmp.path().join("hub"), "m20i")?;
    let mut hub_process = hub.start(&[], &mut log, "hub").await?;

    let host = Machine::new(tmp.path(), "host", &mut log)?;
    host.add_server("hub", &hub, &mut log)?;
    let other = Machine::new(tmp.path(), "other", &mut log)?;
    other.add_server("hub", &hub, &mut log)?;
    let host_name = host.device_name();
    let work = host.work.to_string_lossy().to_string();

    let (session_id, _) =
        host.launch_detached_with(&["--description", DESCRIPTION, "--model", MODEL], &mut log)?;
    let path = format!("/api/v1/sessions/{session_id}");
    // The registration carries the identity as soon as the host's daemon knows
    // it; the version arrives with the recorder's metadata, which may be a
    // re-registration after the first.
    let identified = wait_for_hub(
        &hub,
        &path,
        "the hub names the session's host, agent version, model and description",
        DEADLINE,
        &mut log,
        |body| {
            body["workspace"]["host"].as_str() == Some(host_name.as_str())
                && body["agent"]["agent"]["version"].as_str() == Some(AGENT_VERSION)
                && body["agent"]["model"].as_str() == Some(MODEL)
                && body["description"].as_str() == Some(DESCRIPTION)
        },
    )
    .await;
    if identified.is_err() {
        log.record(format!(
            "the hub's record: {:?}",
            hub_get(&hub, &path).await
        ));
    }
    identified?;

    // `show --json` from the other machine.
    let shown = other.run(
        &["--json", "session", "show", &session_id, "--server", "hub"],
        &mut log,
    )?;
    ensure!(shown.status.success(), "{}", log.context());
    let shown_text = stdout(&shown);
    let shown_json: serde_json::Value = serde_json::from_str(&shown_text)
        .with_context(|| format!("show --json answers JSON; {}", log.context()))?;
    let shown_session = if shown_json.get("session").is_some() {
        &shown_json["session"]
    } else {
        &shown_json
    };
    ensure!(
        shown_session["workspace"]["host"].as_str() == Some(host_name.as_str())
            && shown_session["description"].as_str() == Some(DESCRIPTION)
            && shown_session["agent"]["agent"]["version"].as_str() == Some(AGENT_VERSION)
            && shown_session["agent"]["model"].as_str() == Some(MODEL)
            && shown_session["task"]["prompt"].as_str() == Some(""),
        "show --json --server must name the host, the description, the agent's version and \
         model, and carry no prompt: {shown_text}; {}",
        log.context()
    );
    ensure_no_placeholders(&shown_text, &work, "show --json --server", &log)?;

    // `show` (human) from the other machine.
    let shown = other.run(
        &["session", "show", &session_id, "--server", "hub"],
        &mut log,
    )?;
    ensure!(shown.status.success(), "{}", log.context());
    let shown_text = stdout(&shown);
    for line in [
        format!("Host:      {host_name}\n"),
        format!("Description: {DESCRIPTION}\n"),
        format!("Agent:     claude {AGENT_VERSION} (model: {MODEL}, count: 1)\n"),
        format!("Workspace: not disclosed by its host (runs on {host_name})\n"),
        "Prompt:    not disclosed by its host\n".to_string(),
    ] {
        ensure!(
            shown_text.contains(&line),
            "show --server must print {line:?}: {shown_text}; {}",
            log.context()
        );
    }
    ensure_no_placeholders(&shown_text, &work, "show --server", &log)?;

    // `list --json` and `list` from the other machine.
    let listed = other.run(&["--json", "session", "list", "--server", "hub"], &mut log)?;
    ensure!(listed.status.success(), "{}", log.context());
    let listed_json: serde_json::Value = serde_json::from_slice(&listed.stdout)
        .with_context(|| format!("list --json answers JSON; {}", log.context()))?;
    let item = listed_item(&listed_json, &session_id)
        .with_context(|| format!("list --json lists the session; {}", log.context()))?;
    ensure!(
        item["workspace"]["host"].as_str() == Some(host_name.as_str())
            && item["description"].as_str() == Some(DESCRIPTION)
            && item["agent"]["agent"]["version"].as_str() == Some(AGENT_VERSION)
            && item["task"]["prompt"].as_str() == Some(""),
        "list --json --server must name the host, the description and the agent's version, and \
         carry no prompt: {item}; {}",
        log.context()
    );
    ensure_no_placeholders(&item.to_string(), &work, "list --json --server", &log)?;
    let listed = other.run(&["session", "list", "--server", "hub"], &mut log)?;
    let row = stdout(&listed)
        .lines()
        .find(|line| session_id.starts_with(line.split('\t').next().unwrap_or("-")))
        .map(str::to_string)
        .with_context(|| format!("list --server lists the session; {}", log.context()))?;
    ensure!(
        row.contains(&format!("host: {host_name}")) && row.contains(DESCRIPTION),
        "list --server must show the session's host and description: {row:?}; {}",
        log.context()
    );

    // The host's own view carries the description too.
    let local = host.run(&["session", "show", &session_id], &mut log)?;
    ensure!(
        stdout(&local).contains(&format!("Description: {DESCRIPTION}\n")),
        "the host's own show must print the description; {}",
        log.context()
    );

    // A launch that names neither a model nor a description: the hub learns
    // neither, and says the model was not reported.
    let (bare_id, _) = host.launch_detached(&mut log)?;
    let bare_path = format!("/api/v1/sessions/{bare_id}");
    let bare = wait_for_hub(
        &hub,
        &bare_path,
        "the hub records the bare launch with its version",
        DEADLINE,
        &mut log,
        |body| body["agent"]["agent"]["version"].as_str() == Some(AGENT_VERSION),
    )
    .await?;
    ensure!(
        bare.get("description").is_none() && bare["agent"]["model"].as_str() == Some(""),
        "a launch without --description or --model must send neither: {bare}; {}",
        log.context()
    );
    let shown = other.run(&["session", "show", &bare_id, "--server", "hub"], &mut log)?;
    let shown_text = stdout(&shown);
    ensure!(
        shown_text.contains(&format!(
            "Agent:     claude {AGENT_VERSION} (model: not reported, count: 1)\n"
        )) && !shown_text.contains("Description:"),
        "show --server must say the model was not reported and print no description: \
         {shown_text}; {}",
        log.context()
    );
    ensure_no_placeholders(&shown_text, &work, "show --server of the bare launch", &log)?;

    end_sessions(
        &host,
        &hub,
        &[session_id.as_str(), bare_id.as_str()],
        &mut log,
    )
    .await?;
    hub_process.stop();
    Ok(())
}

/// The model a launch reaches the hub with is the one its agent runs, when
/// `ah` itself was given no `--model`: a `--model` after `--` is the launch's
/// model, and a launch that names none is registered again with the model the
/// agent's transcript reports on its first assistant message, through the
/// session's `model_selected` event (`specs/Auto-Daemonization.md` § AHR
/// streaming upstream, step 0).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_launch_reaches_the_hub_with_the_model_its_agent_runs() -> Result<()> {
    let mut log = TestLog::create(SUITE, "model_its_agent_runs")?;
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let hub = Hub::new(tmp.path().join("hub"), "m20m")?;
    let mut hub_process = hub.start(&[], &mut log, "hub").await?;
    let host = Machine::new(tmp.path(), "host", &mut log)?;
    host.add_server("hub", &hub, &mut log)?;
    // A second machine for the second launch: a recorder ingests the agent's
    // transcripts only while it holds the agent home's lease for its working
    // copy, and the first launch's recorder holds the host's.
    let other = Machine::new(tmp.path(), "other", &mut log)?;
    other.add_server("hub", &hub, &mut log)?;

    const PASSTHROUGH_MODEL: &str = "claude-m20-passthrough-model";
    const REPORTED_MODEL: &str = "claude-m20-reported-model";
    let (passthrough_id, _) =
        host.launch_detached_with(&["--", "--model", PASSTHROUGH_MODEL], &mut log)?;
    let (reported_id, _) = other.launch_detached_with(
        &["--", "--fixture-transcript-model", REPORTED_MODEL],
        &mut log,
    )?;

    let mut failures = Vec::new();
    for (id, model, what) in [
        (
            &passthrough_id,
            PASSTHROUGH_MODEL,
            "the hub names the model chosen after `--`",
        ),
        (
            &reported_id,
            REPORTED_MODEL,
            "the hub names the model the agent's transcript reports",
        ),
    ] {
        let path = format!("/api/v1/sessions/{id}");
        // The version arrives with the recorder's metadata: once it is
        // there, the launch's model would be too.
        wait_for_hub(
            &hub,
            &path,
            "the hub records the launch with its version",
            DEADLINE,
            &mut log,
            |body| body["agent"]["agent"]["version"].as_str() == Some(AGENT_VERSION),
        )
        .await?;
        if let Err(error) = wait_for_hub(
            &hub,
            &path,
            what,
            Duration::from_secs(60),
            &mut log,
            |body| body["agent"]["model"].as_str() == Some(model),
        )
        .await
        {
            failures.push(format!("{what}: {error}"));
        }
    }

    // Each session ends before its machine's daemon is stopped, so no
    // recorder still running reconnects and starts a daemon of its own.
    for (machine, id) in [(&host, &passthrough_id), (&other, &reported_id)] {
        let _ = machine.run(&["session", "prompt", id, "QUIT"], &mut log)?;
        let ended = wait_for_hub(
            &hub,
            &format!("/api/v1/sessions/{id}"),
            "the session ends",
            DEADLINE,
            &mut log,
            |body| body["status"].as_str().is_some_and(is_terminal),
        )
        .await;
        if let Err(error) = ended {
            failures.push(format!("{id}: {error}"));
        }
    }
    hub_process.stop();
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

/// The task id of the Monitor the resumed agent starts.
const RESUMED_MONITOR: &str = "bm20resumed";

/// A hub and a host whose agent resumes the Claude Code session `NATIVE_ID`
/// in place (`-- --resume <id>`, how the fleet restores its sessions after a
/// restart). The session's transcript exists before the launch, in the store
/// of the host's own home (`--home-isolation host`), ends with an earlier
/// answer, and its first record declares the session `declared`. When
/// `writes`, the resumed agent appends a turn of `RESUMED_MODEL` that starts a
/// Monitor (`RESUMED_MONITOR`); otherwise it stays idle and writes nothing.
struct ResumedLaunch {
    hub: Hub,
    hub_process: ChildGuard,
    host: Machine,
    id: String,
    log: TestLog,
    /// The transcript the agent resumes.
    transcript: PathBuf,
}

const NATIVE_ID: &str = "3f0b6c2e-8d4a-4e7b-9c1d-2a5e6f7a8b9c";
const RESUMED_MODEL: &str = "claude-m20-resumed-model";

async fn resumed_launch(
    tmp: &Path,
    label: &str,
    hub_name: &str,
    declared: &str,
    writes: bool,
) -> Result<ResumedLaunch> {
    const EARLIER_MODEL: &str = "claude-m20-earlier-model";
    let mut log = TestLog::create(SUITE, label)?;
    let hub = Hub::new(tmp.join("hub"), hub_name)?;
    let hub_process = hub.start(&[], &mut log, "hub").await?;
    let mut host = Machine::new(tmp, "host", &mut log)?;
    // `--home-isolation host` runs the agent in the user's real home, which
    // `ah` reads from the password database: this machine's root stands in
    // for it, its daemon included.
    let real_home = host.root.to_string_lossy().to_string();
    host.env.push(("_AH_TEST_HOME".to_string(), real_home));
    host.add_server("hub", &hub, &mut log)?;

    let cwd = host.work.canonicalize()?;
    let cwd_text = cwd.to_string_lossy().to_string();
    let slug: String = cwd_text
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let store = host.root.join(".claude").join("projects").join(slug);
    std::fs::create_dir_all(&store)?;
    let record = |kind: &str, uuid: &str, parent: Option<&str>, message: serde_json::Value| {
        serde_json::json!({
            "parentUuid": parent,
            "isSidechain": false,
            "userType": "external",
            "cwd": cwd_text,
            "sessionId": declared,
            "version": "1.2.3",
            "type": kind,
            "message": message,
            "uuid": uuid,
            "timestamp": "2026-11-01T09:00:00.000Z",
        })
        .to_string()
    };
    let transcript = store.join(format!("{NATIVE_ID}.jsonl"));
    std::fs::write(
        &transcript,
        format!(
            "{}\n{}\n",
            record(
                "user",
                "00000000-0000-4000-8000-0000000000b1",
                None,
                serde_json::json!({"role": "user", "content": "earlier"}),
            ),
            record(
                "assistant",
                "00000000-0000-4000-8000-0000000000b2",
                Some("00000000-0000-4000-8000-0000000000b1"),
                serde_json::json!({
                    "role": "assistant",
                    "model": EARLIER_MODEL,
                    "content": [{"type": "text", "text": "earlier answer"}],
                    "id": "msg_0",
                    "type": "message",
                }),
            ),
        ),
    )?;

    let mut args = vec!["--home-isolation", "host", "--", "--resume", NATIVE_ID];
    if writes {
        args.extend([
            "--fixture-transcript-model",
            RESUMED_MODEL,
            "--fixture-transcript-monitor",
            RESUMED_MONITOR,
        ]);
    }
    let (id, _) = host.launch_detached_with(&args, &mut log)?;
    wait_for_hub(
        &hub,
        &format!("/api/v1/sessions/{id}"),
        "the hub records the launch with its version",
        DEADLINE,
        &mut log,
        |body| body["agent"]["agent"]["version"].as_str() == Some(AGENT_VERSION),
    )
    .await?;
    Ok(ResumedLaunch {
        hub,
        hub_process,
        host,
        id,
        log,
        transcript,
    })
}

impl ResumedLaunch {
    /// Ends the session and the hub; the first of `outcomes` that failed, if any.
    async fn end(mut self, outcomes: Vec<Result<serde_json::Value>>) -> Result<()> {
        let path = format!("/api/v1/sessions/{}", self.id);
        let _ = self.host.run(&["session", "prompt", &self.id, "QUIT"], &mut self.log)?;
        let ended = wait_for_hub(
            &self.hub,
            &path,
            "the session ends",
            DEADLINE,
            &mut self.log,
            |body| body["status"].as_str().is_some_and(is_terminal),
        )
        .await;
        self.hub_process.stop();
        for outcome in outcomes {
            outcome?;
        }
        ended?;
        Ok(())
    }
}

/// Every class a session's state counts or names as unobservable.
const STATE_CLASSES: [&str; 6] = [
    "sub_agents",
    "tool_executions",
    "background",
    "watchers",
    "schedules",
    "queued_input",
];

/// The classes a session's state names as unobservable on the hub.
fn hub_unobservable(body: &serde_json::Value) -> Vec<&str> {
    body["state_unobservable"]
        .as_array()
        .map(|names| names.iter().filter_map(|name| name.as_str()).collect())
        .unwrap_or_default()
}

/// A launch that resumes a Claude Code session in place reaches the hub with
/// the model the resumed agent runs, and with the background work it starts.
/// Claude Code goes on writing the session's existing transcript, which the
/// recorder ignores unless it knows the launch resumes that session
/// (`specs/AHR-Event-Fusion.md`, "Native Session Ownership Invariant"); the
/// launch tells it, so the transcript is followed from its length: its next
/// assistant record names the model, and the task ledger reads the Monitor
/// the agent starts. Before the launch told it (fleet pins up to 20), the
/// transcript stayed in the watcher's pre-spawn baseline and the hub showed
/// neither (issue 2026-11-11, ledger-sourced sessions report no background
/// work their screens show).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resumed_launch_reaches_the_hub_with_the_model_its_agent_runs() -> Result<()> {
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let mut launch = resumed_launch(tmp.path(), "resumed_model", "m20r", NATIVE_ID, true).await?;
    let path = format!("/api/v1/sessions/{}", launch.id);
    let named = wait_for_hub(
        &launch.hub,
        &path,
        "the hub names the model the resumed agent runs",
        Duration::from_secs(60),
        &mut launch.log,
        |body| body["agent"]["model"].as_str() == Some(RESUMED_MODEL),
    )
    .await;
    let counted = wait_for_hub(
        &launch.hub,
        &path,
        "the hub counts the Monitor the resumed agent starts, from the task ledger",
        Duration::from_secs(60),
        &mut launch.log,
        |body| {
            body["state_source"].as_str() == Some("claude-task-ledger")
                && body["state_counts"]["watchers"].as_u64() == Some(1)
                && hub_unobservable(body).is_empty()
        },
    )
    .await;
    launch.end(vec![named, counted]).await
}

/// A resumed launch that writes nothing (the agent idle at its prompt) but
/// whose transcript the recorder follows is observable with zero background
/// work: the earlier process's tasks died with it
/// (`specs/Session-Activity-States.md` T0). A live upgrade confirms such a
/// resumed agent on this record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_resumed_launch_reports_zero_background_work() -> Result<()> {
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let mut launch = resumed_launch(tmp.path(), "resumed_idle", "m20i", NATIVE_ID, false).await?;
    let path = format!("/api/v1/sessions/{}", launch.id);
    let observable = wait_for_hub(
        &launch.hub,
        &path,
        "the hub counts every class of the idle resumed session as zero",
        Duration::from_secs(60),
        &mut launch.log,
        |body| {
            body["state_source"].as_str() == Some("claude-task-ledger")
                && hub_unobservable(body).is_empty()
                && STATE_CLASSES
                    .iter()
                    .all(|class| body["state_counts"][class].as_u64() == Some(0))
        },
    )
    .await;
    launch.end(vec![observable]).await
}

/// A resumed launch whose transcript the recorder does not follow (here, its
/// first record declares another session, so the recorder records as one
/// that resumes nothing and the transcript stays in the watcher's pre-spawn
/// baseline) never has its watcher follow the agent's main transcript. Its
/// state names the ledger's classes as unobservable, so the hub never shows
/// the Monitor the agent starts as zero background work
/// (`specs/Session-Activity-States.md` T0, OD-19 (c)).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resumed_transcript_the_recorder_does_not_follow_reports_its_classes_unobservable()
-> Result<()> {
    const OTHER_SESSION: &str = "9e8d7c6b-5a49-4382-a1b0-c9d8e7f6a5b4";
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let mut launch = resumed_launch(
        tmp.path(),
        "resumed_unfollowed",
        "m20u",
        OTHER_SESSION,
        true,
    )
    .await?;
    let path = format!("/api/v1/sessions/{}", launch.id);
    // The agent has started its Monitor, in the transcript it resumes.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !std::fs::read_to_string(&launch.transcript)
        .unwrap_or_default()
        .contains("toolu_m20_monitor")
    {
        ensure!(
            Instant::now() < deadline,
            "the agent never wrote its Monitor; {}",
            launch.log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    // Longer than the recorder's one-second state tick and the watcher's
    // latency: anything it would publish for the Monitor is on the hub.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let reported = match hub_get(&launch.hub, &path).await {
        Some(body) => {
            launch.log.record(format!("after the Monitor: {body}"));
            let unobservable = hub_unobservable(&body);
            let missing: Vec<&str> = STATE_CLASSES
                .iter()
                .copied()
                .filter(|class| !unobservable.contains(class))
                .collect();
            if body["state_source"].as_str() == Some("claude-task-ledger") && missing.is_empty() {
                Ok(body)
            } else {
                Err(anyhow::anyhow!(
                    "the hub must name every class unobservable, not zero; not named: \
                     {missing:?}; {body}; {}",
                    launch.log.context()
                ))
            }
        }
        None => Err(anyhow::anyhow!("the hub has no session {}", launch.id)),
    };
    launch.end(vec![reported]).await
}

/// The Manager block stored in the `runtime_config` of session `id` in the
/// SQLite database at `db_path` (`manager_request`, the key a task's is stored
/// under); `None` when the row has none, `Err` when there is no row.
async fn stored_manager_block(db_path: &Path, id: &str) -> Result<Option<serde_json::Value>> {
    use sqlx::Row;
    let pool = oss_hub_harness::server_db(db_path).await?;
    let row = sqlx::query("SELECT runtime_config FROM sessions WHERE id = ?")
        .bind(id)
        .fetch_optional(&pool)
        .await?
        .with_context(|| format!("no session row {id} in {}", db_path.display()))?;
    let config: Option<String> = row.try_get("runtime_config")?;
    let config: serde_json::Value = match config {
        Some(text) => serde_json::from_str(&text)?,
        None => serde_json::Value::Null,
    };
    Ok(config.get("manager_request").filter(|block| !block.is_null()).cloned())
}

/// BRM6 (operator decision 2026-11-24, `specs/Manager-Agent.md` FM-AREQ8): a
/// direct launch that consents to the Manager (`--auto-answer`,
/// `--auto-answer-timing`) carries the same block a task does, on its row on
/// the machine that runs it and on the hub its daemon registers it with,
/// where the evaluation scheduler enforces it. A launch that consents to
/// nothing carries no block in either place, so the Manager there may only
/// draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_launch_carries_its_manager_consent_to_the_hub() -> Result<()> {
    let mut log = TestLog::create(SUITE, "manager_consent")?;
    let tmp = tempfile::Builder::new().prefix("ah-m20-").tempdir_in("/tmp")?;
    let hub = Hub::new(tmp.path().join("hub"), "m20c")?;
    let mut hub_process = hub.start(&[], &mut log, "hub").await?;
    let host = Machine::new(tmp.path(), "host", &mut log)?;
    host.add_server("hub", &hub, &mut log)?;

    let (consenting, _) = host.launch_detached_with(
        &[
            "--auto-answer",
            "questions",
            "--auto-answer-timing",
            "earliest",
        ],
        &mut log,
    )?;
    let (silent, _) = host.launch_detached(&mut log)?;
    for id in [&consenting, &silent] {
        wait_for_hub(
            &hub,
            &format!("/api/v1/sessions/{id}"),
            "the hub records the launch",
            DEADLINE,
            &mut log,
            |body| body["agent"]["agent"]["version"].as_str() == Some(AGENT_VERSION),
        )
        .await?;
    }

    let expected = serde_json::json!({
        "autoAnswer": ["questions"],
        "autoAnswerTiming": "earliest",
    });
    let host_db = host.ah_home.join("daemon.sqlite");
    for (place, db) in [
        ("the host", host_db.as_path()),
        ("the hub", hub.db_path.as_path()),
    ] {
        let block = stored_manager_block(db, &consenting).await?;
        log.record(format!("{place}: consenting launch's block {block:?}"));
        ensure!(
            block.as_ref() == Some(&expected),
            "{place} must store the consenting launch's Manager block {expected}, not {block:?}; {}",
            log.context()
        );
        let block = stored_manager_block(db, &silent).await?;
        ensure!(
            block.is_none(),
            "{place} must store no Manager block for a launch without consent, not {block:?}; {}",
            log.context()
        );
    }

    end_sessions(
        &host,
        &hub,
        &[consenting.as_str(), silent.as_str()],
        &mut log,
    )
    .await?;
    hub_process.stop();
    Ok(())
}
