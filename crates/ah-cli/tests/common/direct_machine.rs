// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One machine running `ah` against a real hub, for the process e2e suites
//! that launch sessions directly on a machine and reach them through the hub
//! (`direct_sessions_reach_hub_m20.rs`, Self-Hosted-Fleet M20, and
//! `fm25_fleet_manager_e2e.rs`, the Manager on one daemon answering a session
//! on another).
//!
//! A [`Machine`] is its own `HOME`, `AH_HOME`, runtime and socket directories
//! and device name, with a working copy and a deterministic fake `claude`
//! behind the production `AH_CLAUDE_BINARY` override. Its daemon is the real
//! per-user daemon, auto-spawned by `ah` or started with
//! [`Machine::serve_daemon`]. The hub helpers read the hub's REST API and its
//! terminal WebSocket with the hub's API key.
//!
//! Each suite includes this file with `#[path]` beside
//! `common/oss_hub_harness.rs`, which it declares as `mod oss_hub_harness` at
//! its root.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result, bail, ensure};
use futures::StreamExt;
use ssz::{Decode, Encode};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::oss_hub_harness::{ChildGuard, Hub, TestLog, ah_bin};

/// What the agent prints first, so an attachment has something to replay.
pub const READY_MARKER: &str = "direct-session-ready-5d2a";

/// A launch stands up a recorder and a daemon; the hub's first start runs its
/// migrations. Generous for a loaded host; every wait polls.
pub const DEADLINE: Duration = Duration::from_secs(180);

pub fn git(dir: &Path, args: &[&str]) -> Result<()> {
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
pub const FIXTURE_TRANSCRIPT: &str = r#"sid=; tmodel=; tmon=; prev=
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
pub struct Machine {
    pub root: PathBuf,
    pub ah_home: PathBuf,
    pub work: PathBuf,
    pub bin: PathBuf,
    pub runtime: PathBuf,
    pub sockets: PathBuf,
    pub session_ids: PathBuf,
    pub received: PathBuf,
    pub log: PathBuf,
    /// Extra environment for every `ah` this machine runs, its daemon included.
    pub env: Vec<(String, String)>,
    /// Variables removed from the environment of every `ah` this machine
    /// runs, its daemon included, beyond the ones [`Self::ah`] always removes.
    pub unset: Vec<&'static str>,
    /// The process ids of the detached recorders this machine's launches
    /// started (`detached: pid <n>`). Dropping the machine waits for them to
    /// end before it stops the daemon: a recorder still running then would
    /// start a new daemon that outlives the test.
    detached: std::sync::Mutex<Vec<i32>>,
}

impl Machine {
    /// A machine under `root/<label>` (kept short: socket paths are bounded).
    pub fn new(root: &Path, label: &str, log: &mut TestLog) -> Result<Self> {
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
            unset: Vec::new(),
            detached: std::sync::Mutex::new(Vec::new()),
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

    pub fn ah(&self, cwd: &Path) -> Command {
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
            // Its own device id. Every machine here runs on one host as one
            // user, from which the production identity is derived, so two
            // machines' daemons would present one id: a hub then takes each
            // one's reverse stream for a reconnect of the other and replaces
            // it, and reaches a session's origin only by chance. The override
            // is read by a `test-support` build only
            // (`ah_account_limits::sync_test_support::DEVICE_ID_OVERRIDE_ENV`).
            .env(
                ah_account_limits::sync_test_support::DEVICE_ID_OVERRIDE_ENV,
                self.device_id(),
            )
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
        for name in &self.unset {
            command.env_remove(name);
        }
        command.envs(self.env.iter().map(|(name, value)| (name, value)));
        command
    }

    /// Replace the fake agent with `script`, the whole text of an executable
    /// `#!/bin/sh` script. The agent [`Self::new`] writes suits a session
    /// that only echoes what it is sent; a suite whose agent does something
    /// else installs its own.
    pub fn install_agent(&self, script: &str) -> Result<()> {
        let agent = self.bin.join("claude");
        std::fs::write(&agent, script)?;
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    /// Start this machine's daemon as `ah daemon serve --idle-timeout 0`, in
    /// the environment [`Self::ah`] gives every `ah` here but without its
    /// two-minute bound, and wait until it listens on its control socket. For
    /// a machine whose daemon must run before any session starts on it (its
    /// Manager scheduler, for one); a launch on a machine without a running
    /// daemon auto-spawns one instead. The guard kills it; [`Drop`] of the
    /// machine stops it through its PID file as well.
    pub fn serve_daemon(&self, log: &mut TestLog) -> Result<ChildGuard> {
        let mut serve = Command::new(ah_bin());
        // The environment `ah` gets everywhere else in these suites.
        for (name, value) in self.ah(&self.work).get_envs() {
            match value {
                Some(value) => serve.env(name, value),
                None => serve.env_remove(name),
            };
        }
        serve
            .args(["daemon", "serve", "--idle-timeout", "0"])
            .current_dir(&self.work)
            .stdin(Stdio::null())
            .stdout(log.stdio()?)
            .stderr(log.stdio()?);
        let mut guard = ChildGuard(Some(serve.spawn().context("spawn ah daemon serve")?));
        let socket = self.ah_home.join("daemon.sock");
        let deadline = Instant::now() + DEADLINE;
        while std::os::unix::net::UnixStream::connect(&socket).is_err() {
            if !guard.is_running() {
                bail!(
                    "ah daemon serve exited before it listened; {}",
                    log.context()
                );
            }
            ensure!(
                Instant::now() < deadline,
                "ah daemon serve never listened on {}; {}",
                socket.display(),
                log.context()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        log.record(format!("daemon serving on {}", socket.display()));
        Ok(guard)
    }

    /// The device id this machine's daemon presents: 32 hex digits derived
    /// from its device name, so each machine of a test has its own.
    pub fn device_id(&self) -> String {
        use std::hash::{Hash, Hasher};
        let halves = [0u8, 1].map(|half| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            (self.device_name(), half).hash(&mut hasher);
            hasher.finish()
        });
        format!("{:016x}{:016x}", halves[0], halves[1])
    }

    /// The device name this machine reports (`AH_DEVICE_NAME`): `m20-<label>`.
    pub fn device_name(&self) -> String {
        format!(
            "m20-{}",
            self.root.file_name().map(|name| name.to_string_lossy()).unwrap_or_default()
        )
    }

    pub fn run(&self, args: &[&str], log: &mut TestLog) -> Result<Output> {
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
    pub fn add_server(&self, name: &str, hub: &Hub, log: &mut TestLog) -> Result<()> {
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
    pub fn launch_detached(&self, log: &mut TestLog) -> Result<(String, Duration)> {
        self.launch_detached_with(&[], log)
    }

    /// [`Self::launch_detached`] with `extra` launcher flags.
    pub fn launch_detached_with(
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
        if let Some(pid) = String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.trim().strip_prefix("detached: pid "))
            // `detached: pid <n>, output <path>`
            .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|pid| pid.parse::<i32>().ok())
        {
            self.detached.lock().unwrap_or_else(|poison| poison.into_inner()).push(pid);
        }
        let id = self.wait_for_session_id(&previous, log)?;
        log.record(format!("launched {id} in {took:?}"));
        Ok((id, took))
    }

    /// `ah claude <extra>` in the foreground, its terminal a pseudo-terminal
    /// this test holds: the owner's own terminal on the session's machine.
    pub fn launch_in_terminal(
        &self,
        extra: &[&str],
        log: &mut TestLog,
    ) -> Result<ForegroundLaunch> {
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
    pub fn wait_for_session_id(&self, previous: &str, log: &mut TestLog) -> Result<String> {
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

    pub fn wait_for_received(&self, needle: &str, timeout: Duration) -> bool {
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

    pub fn daemon_pid(&self) -> Option<i32> {
        std::fs::read_to_string(self.ah_home.join("server.pid"))
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|pid| pid.get("pid").and_then(serde_json::Value::as_i64))
            .and_then(|pid| i32::try_from(pid).ok())
    }

    /// Wait for the detached recorders this machine's launches started to
    /// end, and ask any still running after a grace period to stop. A
    /// recorder ends once its agent has; one that ends while no daemon runs
    /// starts a new one, so a test that ends its agents calls this before it
    /// stops any daemon of this machine.
    pub fn end_detached(&self) {
        let detached =
            std::mem::take(&mut *self.detached.lock().unwrap_or_else(|poison| poison.into_inner()));
        // SAFETY: `kill` takes no pointers; signal 0 only probes.
        let alive = |pid: i32| unsafe { libc::kill(pid, 0) } == 0;
        let deadline = Instant::now() + Duration::from_secs(10);
        while detached.iter().any(|pid| alive(*pid)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        for pid in detached.iter().filter(|pid| alive(**pid)) {
            // SAFETY: as above.
            unsafe { libc::kill(*pid, libc::SIGTERM) };
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while detached.iter().any(|pid| alive(*pid)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Stop this machine's daemon and wait for it to exit.
    pub fn stop_daemon(&self) {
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
pub struct ForegroundLaunch {
    pub child: Box<dyn portable_pty::Child + Send + Sync>,
    pub writer: Box<dyn std::io::Write + Send>,
    pub screen: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
    pub session_id: String,
}

impl ForegroundLaunch {
    /// Type a line at the session's own terminal.
    pub fn type_line(&mut self, line: &str) -> Result<()> {
        use std::io::Write as _;
        self.writer.write_all(format!("{line}\r").as_bytes())?;
        self.writer.flush()?;
        Ok(())
    }

    pub fn screen(&self) -> String {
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
        self.end_detached();
        self.stop_daemon();
        // The agent's own watchdog bounds its life; ask it to leave now.
        let _ = std::fs::remove_file(&self.session_ids);
    }
}

/// `GET` a hub path with the hub's API key; `None` for a non-success status.
pub async fn hub_get(hub: &Hub, path: &str) -> Option<serde_json::Value> {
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

pub async fn wait_for_hub(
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

pub fn is_terminal(status: &str) -> bool {
    matches!(
        status,
        "stopped" | "completed" | "failed" | "cancelled" | "finished" | "reclaimed"
    )
}

pub fn frame(msg: &TaskManagerMessage) -> Vec<u8> {
    let body = msg.as_ssz_bytes();
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

pub fn unframe(bytes: &[u8]) -> Option<TaskManagerMessage> {
    let len = u32::from_le_bytes(bytes.get(0..4)?.try_into().ok()?) as usize;
    TaskManagerMessage::from_ssz_bytes(bytes.get(4..4 + len)?).ok()
}

pub type HubTerminal =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Open the hub's terminal WebSocket of `session_id` (binary framing).
pub async fn open_hub_terminal(hub: &Hub, session_id: &str, mode: &str) -> Result<HubTerminal> {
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
pub async fn read_terminal_until(
    socket: &mut HubTerminal,
    needle: &str,
    timeout: Duration,
) -> String {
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
