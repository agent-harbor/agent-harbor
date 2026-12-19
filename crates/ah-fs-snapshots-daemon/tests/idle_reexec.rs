// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process-level tests of idle re-exec, the OpenRC hot upgrade
//! (specs/Daemon-Hot-Upgrades.md, "Under OpenRC: idle re-exec").
//!
//! Each case launches the real daemon binary with `--replace-via` naming a
//! test launcher, sends it SIGHUP as `rc-service ah-fs-snapshots-daemon
//! upgrade` does, and observes the same process from outside: its PID, its
//! descriptors, its log, and clients talking to its socket.
//!
//! Stand-ins, and why:
//! - The launcher is a shell script in the test's directory, not the
//!   packaged `/usr/bin/ah-fs-snapshots-daemon`, which resolves the activated
//!   payload from `/var/lib/agent-harbor`. The property under test is the
//!   daemon's exec and intake, not the launcher's resolution, which the
//!   Alpine container test covers. The script records each run and pauses
//!   before it executes the daemon, so connections made during the exec
//!   window are certain to wait in the listener's backlog.
//! - The FUSE mount host is a shell loop, as in `signal_shutdown.rs`: a real
//!   one needs root and the FUSE kernel module, and only its liveness is
//!   under test here.
//!
//! The daemon runs as the test's own user, so `--replace-via` accepts the
//! runner-owned launcher (the rule is "owned by root or by the daemon's
//! user"); there is no test-only switch in the daemon.

#![cfg(target_os = "linux")]

use ah_fs_snapshots_daemon::client::{
    AgentHarborFsFuseBackstore, AgentHarborFsFuseMountRequest, AgentHarborFsMaterializationMode,
    DaemonClient,
};
use ah_fs_snapshots_daemon::types::{Request, Response};
use ah_process_output::ReliableOutput;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

type TestResult<T = ()> = Result<T, String>;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(25);
/// How long the launcher pauses before it executes the daemon.
const LAUNCHER_PAUSE: &str = "0.5";
/// The descriptor number of a non-close-on-exec file the old image holds,
/// which must not reach the new image.
const LEAK_CANDIDATE_FD: i32 = 57;

struct Case {
    _temp: tempfile::TempDir,
    root: PathBuf,
    socket: PathBuf,
    launcher_log: PathBuf,
    daemon_log: PathBuf,
    _fuse_runtime: PathBuf,
    fuse_mount: PathBuf,
    daemon: Option<Child>,
    pid: u32,
}

impl Case {
    /// Start the daemon. `replace_via` adds `--replace-via <launcher>`.
    fn start(name: &str, replace_via: bool) -> TestResult<Self> {
        Self::start_with(name, replace_via, &[])
    }

    /// [`Self::start`], with `extra` appended to the daemon's arguments.
    fn start_with(name: &str, replace_via: bool, extra: &[&str]) -> TestResult<Self> {
        let temp = tempfile::Builder::new()
            .prefix(&format!("ah-idle-reexec-{name}-"))
            .tempdir()
            .map_err(|e| format!("tempdir: {e}"))?;
        let root = temp.path().to_path_buf();
        let socket = root.join("ah-fs-snapshots-daemon");
        let launcher_log = root.join("launcher.log");
        let daemon_log = root.join("daemon.log");
        let fuse_runtime = root.join("fuse-runtime");
        // The daemon serves FUSE mount points only under its per-user root
        // `<base>/<uid>` (`containment`), and the cases request them as this
        // process's euid. The base and the per-user root are the daemon's
        // and writable by nobody else, whatever the umask.
        let user_root_base = root.join("run/agentharborfsd");
        // SAFETY: geteuid has no preconditions.
        let user_root = user_root_base.join(unsafe { libc::geteuid() }.to_string());
        for dir in [&user_root_base, &user_root] {
            std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("chmod {}: {e}", dir.display()))?;
        }
        let fuse_mount = user_root.join("fuse-mount");
        for dir in [&fuse_runtime, &fuse_mount] {
            std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
        }
        let launcher = root.join("launcher");
        write_script(
            &launcher,
            &format!(
                r#"#!/bin/sh
# Test launcher: records each run, pauses, then executes the daemon.
if [ "${{1:-}}" = "--version" ]; then
  printf 'probe\n' >> '{log}'
  if [ -e '{root}/fail-probe' ]; then exit 1; fi
  exec '{daemon}' --version
fi
printf 'launch\n' >> '{log}'
sleep {pause}
exec '{daemon}' "$@"
"#,
                log = launcher_log.display(),
                root = root.display(),
                daemon = env!("CARGO_BIN_EXE_ah-fs-snapshots-daemon"),
                pause = LAUNCHER_PAUSE,
            ),
        )?;
        let fuse_host = root.join("fake-fuse-host");
        write_script(
            &fuse_host,
            r#"#!/bin/sh
mountpoint=
for argument in "$@"; do mountpoint=$argument; done
mkdir -p "$mountpoint/.agentharborfs"
sleep 300 &
child=$!
trap 'kill "$child" 2>/dev/null; rm -f "$mountpoint/.agentharborfs/control"; exit 0' TERM INT
: > "$mountpoint/.agentharborfs/control"
wait "$child"
"#,
        )?;

        // A file the old image holds open without close-on-exec, as a PTY or
        // a descriptor received over SCM_RIGHTS may be.
        let leak = File::create(root.join("leak-candidate")).map_err(|e| format!("leak: {e}"))?;
        let leak_fd = leak.as_raw_fd();

        // The daemon writes its log (JSON lines) to --log-file; its stdout
        // and stderr go beside it.
        let log = File::create(root.join("daemon.out")).map_err(|e| format!("daemon out: {e}"))?;
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah-fs-snapshots-daemon"));
        // No `--unrestricted`: a production build refuses to start with it,
        // and these cases make no ZFS or Btrfs request.
        command
            .arg("--socket-path")
            .arg(&socket)
            .arg("--log-level")
            .arg("debug")
            .arg("--log-file")
            .arg(&daemon_log);
        if replace_via {
            command.arg("--replace-via").arg(&launcher);
        }
        command.args(extra);
        command
            // The dev shell exports RUST_LOG=error, which would hide the
            // operation lines these cases read.
            .env("RUST_LOG", "info")
            .env("AGENTHARBORFS_FUSE_RUNTIME_DIR", &fuse_runtime)
            .env("AGENTHARBORFS_FUSE_HOST_BIN", &fuse_host)
            .env("AGENTHARBORFSD_USER_ROOT", &user_root_base)
            .env_remove("LISTEN_FDS")
            .env_remove("LISTEN_PID")
            .env_remove("LISTEN_FDNAMES")
            .stdin(Stdio::null())
            .stdout(Stdio::from(
                log.try_clone().map_err(|e| format!("dup log: {e}"))?,
            ))
            .stderr(Stdio::from(log))
            .process_group(0);
        // SAFETY: dup2 and fcntl are async-signal-safe; the closure touches
        // only the inherited descriptor numbers.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(leak_fd, LEAK_CANDIDATE_FD) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let daemon = command.spawn().map_err(|e| format!("spawn daemon: {e}"))?;
        drop(leak);
        let pid = daemon.id();
        let mut case = Self {
            _temp: temp,
            root,
            socket,
            launcher_log,
            daemon_log,
            _fuse_runtime: fuse_runtime,
            fuse_mount,
            daemon: Some(daemon),
            pid,
        };
        case.wait_until(STARTUP_TIMEOUT, "the daemon answers ping", |case| {
            case.ensure_running()?;
            Ok(case.client().ping().is_ok())
        })?;
        Ok(case)
    }

    fn client(&self) -> DaemonClient {
        DaemonClient::with_socket_path(&self.socket).with_io_timeout(Duration::from_secs(10))
    }

    fn ensure_running(&mut self) -> TestResult {
        match self.daemon.as_mut().map(|child| child.try_wait()) {
            Some(Ok(None)) => Ok(()),
            Some(Ok(Some(status))) => Err(format!(
                "daemon exited with {status}; log:\n{}",
                self.log_text()
            )),
            Some(Err(e)) => Err(format!("wait daemon: {e}")),
            None => Err("daemon already reaped".to_string()),
        }
    }

    fn wait_until(
        &mut self,
        limit: Duration,
        what: &str,
        mut ready: impl FnMut(&mut Self) -> TestResult<bool>,
    ) -> TestResult {
        let deadline = Instant::now() + limit;
        loop {
            if ready(self)? {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "timed out after {limit:?} waiting for {what}; daemon log:\n{}",
                    self.log_text()
                ));
            }
            thread::sleep(POLL);
        }
    }

    fn signal(&self, signal: libc::c_int) -> TestResult {
        // SAFETY: kill targets the daemon this case spawned.
        if unsafe { libc::kill(self.pid as libc::pid_t, signal) } != 0 {
            return Err(format!("kill: {}", std::io::Error::last_os_error()));
        }
        Ok(())
    }

    fn launcher_lines(&self, kind: &str) -> usize {
        std::fs::read_to_string(&self.launcher_log)
            .unwrap_or_default()
            .lines()
            .filter(|line| *line == kind)
            .count()
    }

    /// The daemon's log, then what it wrote to stdout and stderr.
    fn log_text(&self) -> String {
        let log = std::fs::read_to_string(&self.daemon_log).unwrap_or_default();
        let out = std::fs::read_to_string(self.root.join("daemon.out")).unwrap_or_default();
        format!("{log}{out}")
    }

    fn log_has(&self, needle: &str) -> bool {
        self.log_text().contains(needle)
    }

    /// Wait (without `&mut self`) until the log contains `needle`.
    fn wait_until_log(&self, needle: &str) -> TestResult {
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        while !self.log_has(needle) {
            if Instant::now() >= deadline {
                return Err(format!("no {needle} in the log:\n{}", self.log_text()));
            }
            thread::sleep(POLL);
        }
        Ok(())
    }

    fn start_time(&self) -> TestResult<u64> {
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", self.pid))
            .map_err(|e| format!("read stat: {e}"))?;
        // Field 22, counted after the parenthesised command name.
        let after = stat.rsplit_once(')').map(|(_, rest)| rest).unwrap_or("");
        after
            .split_whitespace()
            .nth(19)
            .and_then(|field| field.parse().ok())
            .ok_or_else(|| format!("no start time in {stat:?}"))
    }

    /// The replacement status file the daemon keeps beside its socket
    /// (specs/Daemon-Hot-Upgrades.md, "Under OpenRC: idle re-exec",
    /// "Deadline").
    fn status_path(&self) -> PathBuf {
        self.root.join("replacement-status.json")
    }

    /// The status file's `state`, or `None` when there is no file.
    fn status_state(&self) -> TestResult<Option<String>> {
        let text = match std::fs::read_to_string(self.status_path()) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("read status file: {error}")),
        };
        let status: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("status file {text:?}: {e}"))?;
        Ok(status["state"].as_str().map(str::to_string))
    }

    fn has_fd(&self, fd: i32) -> bool {
        Path::new(&format!("/proc/{}/fd/{fd}", self.pid)).exists()
    }

    /// Wait for the image that replaced the old one to accept requests.
    fn wait_for_replacement(&mut self, launches: usize) -> TestResult {
        self.wait_until(Duration::from_secs(10), "the replacement image", |case| {
            case.ensure_running()?;
            Ok(case.launcher_lines("launch") >= launches
                && case.log_has("replaced_version")
                && case.client().ping().is_ok())
        })
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        if let Some(mut child) = self.daemon.take() {
            // SAFETY: the daemon leads a process group this case created;
            // the negative PID targets only that group (the daemon and the
            // stand-in hosts it spawned into it).
            unsafe {
                libc::kill(-(self.pid as libc::pid_t), libc::SIGKILL);
            }
            let _ = child.wait();
        }
    }
}

fn write_script(path: &Path, contents: &str) -> TestResult {
    std::fs::write(path, contents).map_err(|e| format!("write {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

/// Clients that each send one ping per connection, back to back, and record
/// every failure and the longest round trip.
struct PingStream {
    stop: Arc<AtomicBool>,
    workers: Vec<thread::JoinHandle<(usize, Vec<String>, Duration)>>,
}

impl PingStream {
    fn start(socket: &Path, clients: usize) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let workers = (0..clients)
            .map(|_| {
                let stop = stop.clone();
                let socket = socket.to_path_buf();
                thread::spawn(move || {
                    let client = DaemonClient::with_socket_path(&socket)
                        .with_io_timeout(Duration::from_secs(10));
                    let mut sent = 0;
                    let mut failures = Vec::new();
                    let mut longest = Duration::ZERO;
                    while !stop.load(Ordering::Acquire) {
                        let started = Instant::now();
                        if let Err(error) = client.ping() {
                            failures.push(error.to_string());
                        }
                        longest = longest.max(started.elapsed());
                        sent += 1;
                        thread::sleep(Duration::from_millis(5));
                    }
                    (sent, failures, longest)
                })
            })
            .collect();
        Self { stop, workers }
    }

    fn finish(self) -> (usize, Vec<String>, Duration) {
        self.stop.store(true, Ordering::Release);
        let mut total = 0;
        let mut failures = Vec::new();
        let mut longest = Duration::ZERO;
        for worker in self.workers {
            let (sent, mut failed, slowest) = worker.join().expect("ping worker");
            total += sent;
            failures.append(&mut failed);
            longest = longest.max(slowest);
        }
        (total, failures, longest)
    }
}

fn require(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn run(case: impl FnOnce() -> TestResult) {
    if let Err(error) = case() {
        panic!("{error}");
    }
}

#[test]
fn sighup_replaces_image_keeping_pid_and_socket() {
    run(|| {
        let mut case = Case::start("replace", true)?;
        let start_time = case.start_time()?;
        require(
            case.has_fd(LEAK_CANDIDATE_FD),
            "the old image lacks the leak candidate",
        )?;
        let stream = PingStream::start(&case.socket, 4);
        thread::sleep(Duration::from_millis(200));

        case.signal(libc::SIGHUP)?;
        case.wait_for_replacement(1)?;
        thread::sleep(Duration::from_millis(200));
        let (sent, failures, longest) = stream.finish();

        case.ensure_running()?;
        require(
            case.start_time()? == start_time,
            "the daemon's process was replaced",
        )?;
        require(
            case.launcher_lines("launch") == 1,
            format!("launcher ran {} times", case.launcher_lines("launch")),
        )?;
        // The probe before the exec runs `--version` once. A deferral (the
        // pinging clients may hold the request for a moment) also reads the
        // activated version with `--version` for the deferral report, so the
        // launcher may have seen more than one.
        require(
            case.launcher_lines("probe") >= 1,
            "the launcher was not probed",
        )?;
        require(case.log_has("idle_reexec"), "no idle_reexec log line")?;
        require(
            failures.is_empty(),
            format!("{} of {sent} pings failed: {failures:?}", failures.len()),
        )?;
        // A ping that waited across the launcher's pause proves that the
        // backlog of the listener survived the exec.
        require(
            longest >= Duration::from_millis(400),
            format!("no ping waited across the exec window (longest {longest:?})"),
        )?;
        require(
            !case.has_fd(LEAK_CANDIDATE_FD),
            "the new image inherited a descriptor other than the listener",
        )?;
        Ok(())
    });
}

#[test]
fn replacement_waits_for_held_connection() {
    run(|| {
        let mut case = Case::start("held", true)?;
        let held = UnixStream::connect(&case.socket).map_err(|e| format!("connect: {e}"))?;
        thread::sleep(Duration::from_millis(200));
        case.signal(libc::SIGHUP)?;
        thread::sleep(Duration::from_secs(3));
        case.ensure_running()?;
        require(
            case.launcher_lines("launch") == 0,
            "replaced with a client connected",
        )?;
        require(
            case.log_has("replacement_deferred"),
            format!("no replacement_deferred log line in:\n{}", case.log_text()),
        )?;
        case.client().ping().map_err(|e| format!("old image stopped serving: {e}"))?;

        drop(held);
        case.wait_for_replacement(1)
    });
}

#[test]
fn replacement_waits_for_live_mount_host() {
    run(|| {
        let mut case = Case::start("mount", true)?;
        // SAFETY: geteuid/getegid have no preconditions.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let mount_point = case.fuse_mount.as_os_str().as_encoded_bytes().to_vec();
        let response = case
            .client()
            .send_request(Request::MountAgentHarborFsFuse(
                AgentHarborFsFuseMountRequest {
                    mount_point: mount_point.clone(),
                    uid,
                    gid,
                    allow_other: false,
                    allow_root: true,
                    auto_unmount: false,
                    writeback_cache: false,
                    mount_timeout_ms: 5_000,
                    backstore: AgentHarborFsFuseBackstore::InMemory(Vec::new()),
                    materialization_mode: AgentHarborFsMaterializationMode::default(),
                },
            ))
            .map_err(|e| format!("mount: {e}"))?;
        require(
            matches!(response, Response::AgentHarborFsFuseStatus(_)),
            format!("mount answered {response:?}"),
        )?;

        case.signal(libc::SIGHUP)?;
        thread::sleep(Duration::from_secs(3));
        case.ensure_running()?;
        require(
            case.launcher_lines("launch") == 0,
            "replaced with a live mount host",
        )?;
        require(
            case.log_has("replacement_deferred"),
            format!("no replacement_deferred log line in:\n{}", case.log_text()),
        )?;

        let response = case
            .client()
            .send_request(Request::UnmountAgentHarborFsFuse(mount_point))
            .map_err(|e| format!("unmount: {e}"))?;
        require(
            !matches!(response, Response::Error(_)),
            format!("unmount answered {response:?}"),
        )?;
        case.wait_for_replacement(1)
    });
}

#[test]
fn failing_probe_keeps_old_image_serving() {
    run(|| {
        let mut case = Case::start("probe", true)?;
        std::fs::write(case.root.join("fail-probe"), "").map_err(|e| format!("marker: {e}"))?;
        case.signal(libc::SIGHUP)?;
        case.wait_until(Duration::from_secs(10), "idle_reexec_failed", |case| {
            Ok(case.log_has("idle_reexec_failed"))
        })?;
        case.ensure_running()?;
        require(
            case.launcher_lines("launch") == 0,
            "executed a launcher that failed its probe",
        )?;
        case.client().ping().map_err(|e| format!("old image stopped serving: {e}"))?;
        // The failure is kept where `ah health` and `rc-service ... upgrade`
        // read it.
        let state = case.status_state()?;
        require(
            state.as_deref() == Some("failed"),
            format!("status after a failed replacement: {state:?}"),
        )?;

        // The request was cleared; the next one retries.
        std::fs::remove_file(case.root.join("fail-probe")).map_err(|e| format!("rm: {e}"))?;
        case.signal(libc::SIGHUP)?;
        case.wait_for_replacement(1)?;
        // At least the two probes (a deferral's version read would add one).
        require(
            case.launcher_lines("probe") >= 2,
            "the second request did not probe again",
        )?;
        // Replaced: the state file is gone.
        let state = case.status_state()?;
        require(
            state.is_none(),
            format!("status after the replacement: {state:?}"),
        )
    });
}

#[test]
fn held_past_the_deadline_reports_overdue_keeps_serving_and_replaces_once_idle() {
    run(|| {
        let mut case = Case::start_with("overdue", true, &["--replacement-deadline", "2s"])?;
        let start_time = case.start_time()?;
        let held = UnixStream::connect(&case.socket).map_err(|e| format!("connect: {e}"))?;
        thread::sleep(Duration::from_millis(200));
        case.signal(libc::SIGHUP)?;

        // Before the deadline: deferred, and the state file says pending.
        case.wait_until(Duration::from_secs(5), "the pending state", |case| {
            Ok(case.status_state()?.as_deref() == Some("pending"))
        })?;
        require(
            !case.log_has("replacement_overdue"),
            "overdue before its 2 s deadline",
        )?;

        // Past the deadline: overdue, reported at error level, still the old
        // image, still serving.
        case.wait_until(Duration::from_secs(10), "replacement_overdue", |case| {
            Ok(case.log_has("replacement_overdue")
                && case.status_state()?.as_deref() == Some("overdue"))
        })?;
        let log = case.log_text();
        let overdue_line = log
            .lines()
            .find(|line| line.contains("replacement_overdue"))
            .unwrap_or_default();
        require(
            overdue_line.contains("ERROR"),
            format!("replacement_overdue is not at error level: {overdue_line}"),
        )?;
        require(
            overdue_line.contains("client connection"),
            format!("replacement_overdue does not name the live work: {overdue_line}"),
        )?;
        require(
            log.matches("replacement_overdue").count() == 1,
            "replacement_overdue repeated within its 24 h period",
        )?;
        let status: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(case.status_path()).map_err(|e| format!("read: {e}"))?,
        )
        .map_err(|e| format!("parse: {e}"))?;
        require(
            status["deadline_secs"] == 2
                && status["waited_secs"].as_u64().is_some_and(|secs| secs >= 2)
                && status["version"].as_str().is_some_and(|v| !v.is_empty())
                && status["live_work"][0]["count"] == 1,
            format!("status fields: {status}"),
        )?;
        let mode = std::fs::metadata(case.status_path())
            .map_err(|e| format!("stat: {e}"))?
            .permissions()
            .mode()
            & 0o777;
        require(mode == 0o640, format!("status file mode {mode:o}"))?;
        case.ensure_running()?;
        require(
            case.launcher_lines("launch") == 0,
            "an overdue replacement was forced",
        )?;
        case.client().ping().map_err(|e| format!("old image stopped serving: {e}"))?;

        // The request was kept: the first moment without live work replaces.
        drop(held);
        case.wait_for_replacement(1)?;
        require(
            case.start_time()? == start_time,
            "the daemon's process was replaced",
        )?;
        let state = case.status_state()?;
        require(
            state.is_none(),
            format!("status after the replacement: {state:?}"),
        )
    });
}

#[test]
fn the_deadline_defaults_to_24_hours_and_a_stale_state_file_is_removed_at_start() {
    run(|| {
        let case = Case::start("default-deadline", true)?;
        case.wait_until_log("replacement_deadline_secs")?;
        let log = case.log_text();
        require(
            log.contains("\"replacement_deadline_secs\":86400")
                || log.contains("replacement_deadline_secs=86400"),
            format!("no 24 h deadline in the start line:\n{log}"),
        )?;
        // A state file left by an earlier process (here: written after this
        // daemon started, then a restart of the image) does not survive the
        // next image's start.
        std::fs::write(case.status_path(), "{\"state\":\"overdue\"}")
            .map_err(|e| format!("write: {e}"))?;
        let mut case = case;
        case.signal(libc::SIGHUP)?;
        case.wait_for_replacement(1)?;
        let state = case.status_state()?;
        require(
            state.is_none(),
            format!("a stale state file survived the start: {state:?}"),
        )
    });
}

#[test]
fn a_zero_or_malformed_deadline_is_refused() {
    for value in ["0", "soon", "5x"] {
        let output = Command::new(env!("CARGO_BIN_EXE_ah-fs-snapshots-daemon"))
            .args(["--replacement-deadline", value, "--help"])
            .reliable_output()
            .expect("run the daemon");
        assert!(
            !output.status.success(),
            "--replacement-deadline {value} was accepted"
        );
    }
    // Vacuity guard: the flag exists and takes `--idle-exit-after`'s syntax.
    for value in ["90", "2s", "30min", "24h"] {
        let output = Command::new(env!("CARGO_BIN_EXE_ah-fs-snapshots-daemon"))
            .args(["--replacement-deadline", value, "--help"])
            .reliable_output()
            .expect("run the daemon");
        assert!(
            output.status.success(),
            "--replacement-deadline {value} was refused: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn replaced_image_can_be_replaced_again_and_stops_cleanly() {
    run(|| {
        let mut case = Case::start("twice", true)?;
        case.signal(libc::SIGHUP)?;
        case.wait_for_replacement(1)?;
        case.signal(libc::SIGHUP)?;
        case.wait_until(Duration::from_secs(10), "the second replacement", |case| {
            case.ensure_running()?;
            Ok(case.launcher_lines("launch") == 2 && case.client().ping().is_ok())
        })?;

        case.signal(libc::SIGTERM)?;
        let mut child = case.daemon.take().ok_or("no daemon")?;
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(status) = child.try_wait().map_err(|e| format!("wait: {e}"))? {
                break status;
            }
            if Instant::now() >= deadline {
                case.daemon = Some(child);
                return Err("the replaced daemon did not stop on SIGTERM".to_string());
            }
            thread::sleep(POLL);
        };
        require(
            status.success(),
            format!("the replaced daemon exited with {status}"),
        )?;
        require(
            !case.socket.exists(),
            "the replaced daemon left its socket behind",
        )
    });
}

#[test]
fn without_the_flag_sighup_is_ignored() {
    run(|| {
        let mut case = Case::start("noflag", false)?;
        case.signal(libc::SIGHUP)?;
        thread::sleep(Duration::from_secs(2));
        case.ensure_running()?;
        require(
            case.launcher_lines("launch") == 0,
            "replaced without --replace-via",
        )?;
        case.client().ping().map_err(|e| format!("stopped serving: {e}"))
    });
}

#[test]
fn inherited_variables_with_another_pid_are_ignored() {
    run(|| {
        // A daemon that inherits the re-exec variables from some other
        // process (a stale environment) must bind its socket itself and
        // never adopt the named descriptor.
        let temp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
        let socket = temp.path().join("sock");
        let log = File::create(temp.path().join("log")).map_err(|e| format!("log: {e}"))?;
        let mut daemon = Command::new(env!("CARGO_BIN_EXE_ah-fs-snapshots-daemon"))
            .arg("--socket-path")
            .arg(&socket)
            .arg("--log-file")
            .arg(temp.path().join("daemon.log"))
            .env("RUST_LOG", "info")
            .env("AH_FS_SNAPSHOTS_DAEMON_LISTEN_FD", "3")
            .env("AH_FS_SNAPSHOTS_DAEMON_LISTEN_PID", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::from(
                log.try_clone().map_err(|e| format!("dup: {e}"))?,
            ))
            .stderr(Stdio::from(log))
            .process_group(0)
            .spawn()
            .map_err(|e| format!("spawn: {e}"))?;
        let pid = daemon.id() as libc::pid_t;
        let client =
            DaemonClient::with_socket_path(&socket).with_io_timeout(Duration::from_secs(5));
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        let result = loop {
            if client.ping().is_ok() {
                break Ok(());
            }
            if let Ok(Some(status)) = daemon.try_wait() {
                break Err(format!("daemon exited with {status}"));
            }
            if Instant::now() >= deadline {
                break Err("daemon never answered".to_string());
            }
            thread::sleep(POLL);
        };
        // SAFETY: the negative PID targets the process group this test made.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
        let _ = daemon.wait();
        let text = std::fs::read_to_string(temp.path().join("daemon.log")).unwrap_or_default();
        result?;
        require(
            text.contains("reexec_intake_refused"),
            format!("no reexec_intake_refused line in:\n{text}"),
        )
    });
}
