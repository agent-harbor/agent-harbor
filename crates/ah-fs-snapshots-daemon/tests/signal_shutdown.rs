// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process-level regressions for signal-driven daemon shutdown.
//!
//! These tests deliberately launch the real daemon binary. The managed
//! AgentHarborFS transports are small POSIX shell stand-ins, so the shutdown path is
//! exercised without FUSE privileges or an interposition library. An idle
//! client connection remains open while the signal is delivered; this catches
//! shutdown implementations that wait forever for detached connection tasks.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use ah_fs_snapshots_daemon::client::{
    AgentHarborFsFuseBackstore, AgentHarborFsFuseMountRequest, AgentHarborFsFuseState,
    AgentHarborFsFuseStatusData, AgentHarborFsInterposeMountHints,
    AgentHarborFsInterposeMountRequest, AgentHarborFsInterposeStatusData,
    AgentHarborFsMaterializationMode, DaemonClient,
};
use ah_fs_snapshots_daemon::types::{Request, Response};
use ssz::{Decode, Encode};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type TestResult<T = ()> = Result<T, String>;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(8);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(15);
const PROCESS_EXIT_TIMEOUT: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DaemonMode {
    Socket,
    Stdin,
}

impl DaemonMode {
    fn label(self) -> &'static str {
        match self {
            Self::Socket => "socket",
            Self::Stdin => "stdin",
        }
    }
}

enum TestControl {
    Socket(DaemonClient),
    Stdin {
        input: ChildStdin,
        output: ChildStdout,
    },
}

impl TestControl {
    fn send(&mut self, request: Request) -> TestResult<Response> {
        match self {
            Self::Socket(client) => client
                .send_request(request)
                .map_err(|error| format!("send daemon socket request: {error}")),
            Self::Stdin { input, output } => {
                let request_bytes = request.as_ssz_bytes();
                input
                    .write_all(&(request_bytes.len() as u32).to_be_bytes())
                    .and_then(|()| input.write_all(&request_bytes))
                    .and_then(|()| input.flush())
                    .map_err(|error| format!("write stdin daemon request: {error}"))?;

                let mut len_bytes = [0_u8; 4];
                read_exact_with_timeout(
                    output,
                    &mut len_bytes,
                    Duration::from_secs(5),
                    "stdin daemon response length",
                )?;
                let response_len = u32::from_be_bytes(len_bytes) as usize;
                let mut response_bytes = vec![0_u8; response_len];
                read_exact_with_timeout(
                    output,
                    &mut response_bytes,
                    Duration::from_secs(5),
                    "stdin daemon response body",
                )?;
                Response::from_ssz_bytes(&response_bytes)
                    .map_err(|error| format!("decode stdin daemon response: {error:?}"))
            }
        }
    }

    fn ping(&mut self) -> TestResult {
        match self.send(Request::Ping(Vec::new()))? {
            Response::Success(_) => Ok(()),
            Response::Error(message) => Err(format!(
                "daemon rejected ping: {}",
                String::from_utf8_lossy(&message)
            )),
            response => Err(format!("unexpected ping response: {response:?}")),
        }
    }

    fn mount_fuse(
        &mut self,
        request: AgentHarborFsFuseMountRequest,
    ) -> TestResult<AgentHarborFsFuseStatusData> {
        match self.send(Request::MountAgentHarborFsFuse(request))? {
            Response::AgentHarborFsFuseStatus(status) => Ok(status),
            Response::Error(message) => Err(format!(
                "daemon rejected FUSE mount: {}",
                String::from_utf8_lossy(&message)
            )),
            response => Err(format!("unexpected FUSE mount response: {response:?}")),
        }
    }

    fn mount_interpose(
        &mut self,
        request: AgentHarborFsInterposeMountRequest,
        hints: AgentHarborFsInterposeMountHints,
    ) -> TestResult<AgentHarborFsInterposeStatusData> {
        match self.send(Request::MountAgentHarborFsInterposeWithHints((
            request, hints,
        )))? {
            Response::AgentHarborFsInterposeStatus(status) => Ok(status),
            Response::Error(message) => Err(format!(
                "daemon rejected interpose mount: {}",
                String::from_utf8_lossy(&message)
            )),
            response => Err(format!("unexpected interpose mount response: {response:?}")),
        }
    }
}

fn read_exact_with_timeout(
    output: &mut ChildStdout,
    buffer: &mut [u8],
    wait_limit: Duration,
    description: &str,
) -> TestResult {
    let deadline = Instant::now() + wait_limit;
    let mut offset = 0;
    while offset < buffer.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "timed out after {wait_limit:?} reading {description}"
            ));
        }
        let timeout_ms = remaining.as_millis().min(libc::c_int::MAX as u128) as libc::c_int;
        let mut descriptor = libc::pollfd {
            fd: output.as_raw_fd(),
            events: libc::POLLIN | libc::POLLHUP,
            revents: 0,
        };
        // SAFETY: descriptor points to one initialized pollfd for the duration
        // of the call. poll does not retain the pointer.
        let ready = unsafe { libc::poll(&mut descriptor, 1, timeout_ms) };
        if ready == 0 {
            return Err(format!(
                "timed out after {wait_limit:?} reading {description}"
            ));
        }
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("poll while reading {description}: {error}"));
        }
        match output.read(&mut buffer[offset..]) {
            Ok(0) => return Err(format!("unexpected EOF while reading {description}")),
            Ok(read) => offset += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(format!("read {description}: {error}")),
        }
    }
    Ok(())
}

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn create(test_name: &str) -> TestResult<Self> {
        let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| "crate manifest directory has no repository root".to_string())?;
        let directory = repository_root.join("target/test-logs/ah-fs-snapshots-daemon");
        std::fs::create_dir_all(&directory).map_err(|error| {
            format!("create test log directory {}: {error}", directory.display())
        })?;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| format!("system clock predates UNIX_EPOCH: {error}"))?
            .as_nanos();
        let path = directory.join(format!("{test_name}-{}-{nanos}.log", std::process::id()));
        let file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&path)
            .map_err(|error| format!("create unique test log {}: {error}", path.display()))?;
        Ok(Self { path, file })
    }

    fn append(&mut self, message: impl AsRef<str>) -> TestResult {
        writeln!(self.file, "{}", message.as_ref())
            .map_err(|error| format!("append test log {}: {error}", self.path.display()))
    }

    fn child_writer(&self) -> TestResult<File> {
        OpenOptions::new()
            .append(true)
            .open(&self.path)
            .map_err(|error| format!("open child writer for {}: {error}", self.path.display()))
    }

    fn append_artifact(&mut self, label: &str, path: &Path) -> TestResult {
        let contents = std::fs::read_to_string(path)
            .map_err(|error| format!("read {label} {}: {error}", path.display()))?;
        self.append(format!("\n--- {label}: {} ---\n{contents}", path.display()))
    }
}

struct CasePaths {
    daemon_socket: PathBuf,
    daemon_pid: PathBuf,
    user_root_base: PathBuf,
    user_root: PathBuf,
    fuse_runtime: PathBuf,
    fuse_mount: PathBuf,
    fuse_control: PathBuf,
    fuse_stopped: PathBuf,
    fuse_descendant_pid: PathBuf,
    interpose_runtime: PathBuf,
    interpose_socket: PathBuf,
    interpose_repo: PathBuf,
    interpose_stopped: PathBuf,
    interpose_descendant_pid: PathBuf,
}

impl CasePaths {
    fn new(root: &Path) -> Self {
        let daemon_socket = root.join("daemon.sock");
        // The daemon serves mount points, runtime directories and sockets
        // only under its per-user root `<base>/<uid>` (`containment`), and
        // the cases request them as this process's euid.
        let user_root_base = root.join("run/agentharborfsd");
        // SAFETY: geteuid has no preconditions.
        let user_root = user_root_base.join(unsafe { libc::geteuid() }.to_string());
        let fuse_mount = user_root.join("fuse-mount");
        Self {
            daemon_pid: daemon_socket.with_extension("pid"),
            daemon_socket,
            fuse_runtime: root.join("fuse-runtime"),
            fuse_control: fuse_mount.join(".agentharborfs/control"),
            fuse_mount,
            fuse_stopped: root.join("fuse-stopped"),
            fuse_descendant_pid: root.join("fuse-descendant.pid"),
            interpose_runtime: user_root.join("interpose-runtime"),
            interpose_socket: user_root.join("interpose-runtime/agentharborfs.sock"),
            interpose_repo: root.join("repo"),
            interpose_stopped: root.join("interpose-stopped"),
            interpose_descendant_pid: root.join("interpose-descendant.pid"),
            user_root_base,
            user_root,
        }
    }
}

/// Last-resort cleanup for every error and panic path. The daemon is placed in
/// its own process group before exec, while each managed transport owns a
/// separately tracked process group. None of the group kills can affect the
/// test runner.
struct EmergencyCleanup {
    daemon: Option<Child>,
    daemon_pid: u32,
    process_group: libc::pid_t,
    transport_pids: Vec<libc::pid_t>,
    readiness_paths: Vec<PathBuf>,
    armed: bool,
}

impl EmergencyCleanup {
    fn new(daemon: Child, readiness_paths: Vec<PathBuf>) -> TestResult<Self> {
        let daemon_pid = daemon.id();
        let process_group = libc::pid_t::try_from(daemon_pid)
            .map_err(|_| format!("daemon PID {daemon_pid} does not fit pid_t"))?;
        Ok(Self {
            daemon: Some(daemon),
            daemon_pid,
            process_group,
            transport_pids: Vec::new(),
            readiness_paths,
            armed: true,
        })
    }

    fn daemon_pid(&self) -> u32 {
        self.daemon_pid
    }

    fn track_transport(&mut self, pid: u64) -> TestResult<u32> {
        let pid = u32::try_from(pid).map_err(|_| format!("transport PID {pid} exceeds u32"))?;
        let native = libc::pid_t::try_from(pid)
            .map_err(|_| format!("transport PID {pid} does not fit pid_t"))?;
        if native <= 0 {
            return Err(format!("transport reported invalid PID {pid}"));
        }
        self.transport_pids.push(native);
        Ok(pid)
    }

    fn ensure_daemon_running(&mut self, context: &str) -> TestResult {
        let child = self
            .daemon
            .as_mut()
            .ok_or_else(|| format!("daemon was already reaped while {context}"))?;
        match child.try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(status)) => Err(format!("daemon exited with {status} while {context}")),
            Err(error) => Err(format!("inspect daemon while {context}: {error}")),
        }
    }

    fn wait_for_daemon_exit(&mut self, timeout: Duration) -> TestResult<ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            let status = self
                .daemon
                .as_mut()
                .ok_or_else(|| "daemon child was already consumed".to_string())?
                .try_wait()
                .map_err(|error| format!("wait for daemon: {error}"))?;
            if let Some(status) = status {
                self.daemon.take();
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(format!("daemon did not exit within {timeout:?}"));
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for EmergencyCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }

        // SAFETY: the child was created as the leader of a test-owned process
        // group. Negative-PID kill targets only that group.
        unsafe {
            let _ = libc::kill(-self.process_group, libc::SIGKILL);
            for pid in &self.transport_pids {
                // Each manager also places its child in a dedicated process
                // group, so this kills shell helpers such as the current
                // `sleep` as well as the tracked shell itself.
                let _ = libc::kill(-*pid, libc::SIGKILL);
                let _ = libc::kill(*pid, libc::SIGKILL);
            }
        }

        if let Some(child) = self.daemon.as_mut() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => break,
                    Ok(None) => thread::sleep(POLL_INTERVAL),
                }
            }
        }

        for path in &self.readiness_paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn make_executable_script(path: &Path, contents: &str) -> TestResult {
    std::fs::write(path, contents)
        .map_err(|error| format!("write fake transport {}: {error}", path.display()))?;
    let mut permissions = std::fs::metadata(path)
        .map_err(|error| format!("stat fake transport {}: {error}", path.display()))?
        .permissions();
    permissions.set_mode(0o700);
    std::fs::set_permissions(path, permissions)
        .map_err(|error| format!("chmod fake transport {}: {error}", path.display()))
}

fn create_fake_transports(root: &Path) -> TestResult<(PathBuf, PathBuf)> {
    let fuse = root.join("fake-agentharborfs-fuse-host.sh");
    make_executable_script(
        &fuse,
        r#"#!/bin/sh
set -eu
mountpoint=
for argument in "$@"; do
  mountpoint=$argument
done
mkdir -p "$mountpoint/.agentharborfs"
cleanup() {
  rm -f "$mountpoint/.agentharborfs/control"
  rm -f "$SIGNAL_TEST_FUSE_DESCENDANT_PID"
  : > "$SIGNAL_TEST_FUSE_STOPPED"
  printf '%s\n' "fuse-stopped pid=$$" >> "$SIGNAL_TEST_TRANSPORT_LOG"
  exit 0
}
# POSIX requires dispositions set to SIG_IGN to survive exec. Spawn the
# descendant while TERM/INT are ignored, then restore cleanup handlers only in
# this supervisor shell. A correct daemon must escalate from group TERM to KILL
# after the shell exits while the descendant intentionally remains alive.
trap '' TERM INT HUP
sleep 300 &
descendant=$!
printf '%s\n' "$descendant" > "$SIGNAL_TEST_FUSE_DESCENDANT_PID"
trap cleanup TERM INT
: > "$mountpoint/.agentharborfs/control"
printf '%s\n' "fuse-started pid=$$ descendant=$descendant control=$mountpoint/.agentharborfs/control" >> "$SIGNAL_TEST_TRANSPORT_LOG"
wait "$descendant"
"#,
    )?;

    let interpose = root.join("fake-agentharborfs-daemon.sh");
    make_executable_script(
        &interpose,
        r#"#!/bin/sh
set -eu
socket=$1
mkdir -p "$(dirname "$socket")"
cleanup() {
  rm -f "$socket"
  rm -f "$SIGNAL_TEST_INTERPOSE_DESCENDANT_PID"
  : > "$SIGNAL_TEST_INTERPOSE_STOPPED"
  printf '%s\n' "interpose-stopped pid=$$" >> "$SIGNAL_TEST_TRANSPORT_LOG"
  exit 0
}
trap '' TERM INT HUP
sleep 300 &
descendant=$!
printf '%s\n' "$descendant" > "$SIGNAL_TEST_INTERPOSE_DESCENDANT_PID"
trap cleanup TERM INT
: > "$socket"
printf '%s\n' "interpose-started pid=$$ descendant=$descendant socket=$socket" >> "$SIGNAL_TEST_TRANSPORT_LOG"
wait "$descendant"
"#,
    )?;
    Ok((fuse, interpose))
}

fn wait_until(
    timeout: Duration,
    description: &str,
    mut predicate: impl FnMut() -> TestResult<bool>,
) -> TestResult {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate()? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out after {timeout:?} waiting for {description}"
            ));
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn wait_for_daemon_ready(
    cleanup: &mut EmergencyCleanup,
    client: &DaemonClient,
    socket: &Path,
) -> TestResult {
    let mut last_ping_error = None;
    wait_until(STARTUP_TIMEOUT, "daemon socket and successful ping", || {
        cleanup.ensure_daemon_running("waiting for startup")?;
        if !socket.exists() {
            return Ok(false);
        }
        match client.ping() {
            Ok(()) => Ok(true),
            Err(error) => {
                last_ping_error = Some(error.to_string());
                Ok(false)
            }
        }
    })
    .map_err(|error| match last_ping_error {
        Some(last) => format!("{error}; last ping error: {last}"),
        None => error,
    })
}

fn send_signal(pid: u32, signal: libc::c_int) -> TestResult {
    let pid = libc::pid_t::try_from(pid).map_err(|_| format!("PID {pid} does not fit pid_t"))?;
    // SAFETY: `pid` belongs to the test-owned daemon and `signal` is one of the
    // fixed POSIX signals selected by the test.
    if unsafe { libc::kill(pid, signal) } == 0 {
        Ok(())
    } else {
        Err(format!(
            "send signal {signal} to PID {pid}: {}",
            std::io::Error::last_os_error()
        ))
    }
}

fn process_exists(pid: u32) -> TestResult<bool> {
    let pid = libc::pid_t::try_from(pid).map_err(|_| format!("PID {pid} does not fit pid_t"))?;
    // SAFETY: signal zero performs only an existence/permission check.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(false)
    } else if error.raw_os_error() == Some(libc::EPERM) {
        Ok(true)
    } else {
        Err(format!("probe PID {pid}: {error}"))
    }
}

fn process_group_exists(process_group: libc::pid_t) -> TestResult<bool> {
    // SAFETY: signal zero does not deliver a signal. The negative PID probes
    // the process group that the test created for the daemon before exec.
    if unsafe { libc::kill(-process_group, 0) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(false)
    } else if error.raw_os_error() == Some(libc::EPERM) {
        Ok(true)
    } else {
        Err(format!("probe process group {process_group}: {error}"))
    }
}

fn read_pid(path: &Path) -> TestResult<u32> {
    let contents = std::fs::read_to_string(path)
        .map_err(|error| format!("read PID file {}: {error}", path.display()))?;
    contents
        .trim()
        .parse::<u32>()
        .map_err(|error| format!("parse PID file {} ({contents:?}): {error}", path.display()))
}

fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

fn decoded_path(bytes: Vec<u8>, label: &str) -> TestResult<PathBuf> {
    String::from_utf8(bytes)
        .map(PathBuf::from)
        .map_err(|error| format!("{label} is not UTF-8: {error}"))
}

fn directory_entries(path: &Path) -> TestResult<Vec<String>> {
    let mut entries = std::fs::read_dir(path)
        .map_err(|error| format!("read directory {}: {error}", path.display()))?
        .map(|entry| {
            entry
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .map_err(|error| format!("read entry in {}: {error}", path.display()))
        })
        .collect::<TestResult<Vec<_>>>()?;
    entries.sort();
    Ok(entries)
}

fn require(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn run_signal_case(
    log: &mut TestLog,
    mode: DaemonMode,
    signal: libc::c_int,
    exercise_sighup: bool,
) -> TestResult {
    let temp = tempfile::Builder::new()
        .prefix("ah-daemon-signal-")
        .tempdir()
        .map_err(|error| format!("create test directory: {error}"))?;
    let paths = CasePaths::new(temp.path());
    // The base and the per-user root are the daemon's and writable by nobody
    // else (`UserRoot::open`), whatever the umask.
    for directory in [&paths.user_root_base, &paths.user_root] {
        std::fs::create_dir_all(directory)
            .map_err(|error| format!("create {}: {error}", directory.display()))?;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("chmod {}: {error}", directory.display()))?;
    }
    for directory in [
        &paths.fuse_runtime,
        &paths.fuse_mount,
        &paths.interpose_runtime,
        &paths.interpose_repo,
    ] {
        std::fs::create_dir_all(directory)
            .map_err(|error| format!("create {}: {error}", directory.display()))?;
    }
    let (fake_fuse, fake_interpose) = create_fake_transports(temp.path())?;

    log.append(format!(
        "starting case mode={} signal={signal} root={} fuse={} interpose={}",
        mode.label(),
        temp.path().display(),
        fake_fuse.display(),
        fake_interpose.display()
    ))?;
    let stderr = log.child_writer()?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah-fs-snapshots-daemon"));
    // No `--unrestricted`: a production build refuses to start with it, and
    // these cases make no ZFS or Btrfs request.
    command
        .arg("--socket-path")
        .arg(&paths.daemon_socket)
        .arg("--log-level")
        .arg("debug")
        .env("AGENTHARBORFS_FUSE_RUNTIME_DIR", &paths.fuse_runtime)
        .env("AGENTHARBORFS_FUSE_HOST_BIN", &fake_fuse)
        .env(
            "AGENTHARBORFS_INTERPOSE_RUNTIME_DIR",
            &paths.interpose_runtime,
        )
        .env("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &fake_interpose)
        .env("AGENTHARBORFSD_USER_ROOT", &paths.user_root_base)
        .env("SIGNAL_TEST_TRANSPORT_LOG", &log.path)
        .env("SIGNAL_TEST_FUSE_STOPPED", &paths.fuse_stopped)
        .env(
            "SIGNAL_TEST_FUSE_DESCENDANT_PID",
            &paths.fuse_descendant_pid,
        )
        .env("SIGNAL_TEST_INTERPOSE_STOPPED", &paths.interpose_stopped)
        .env(
            "SIGNAL_TEST_INTERPOSE_DESCENDANT_PID",
            &paths.interpose_descendant_pid,
        )
        .env_remove("LISTEN_FDS")
        .env_remove("LISTEN_FDNAMES")
        .env_remove("LISTEN_PID")
        .stderr(Stdio::from(stderr))
        .process_group(0);
    match mode {
        DaemonMode::Socket => {
            command.stdout(Stdio::from(log.child_writer()?));
        }
        DaemonMode::Stdin => {
            command.arg("--stdin-mode").stdin(Stdio::piped()).stdout(Stdio::piped());
        }
    }
    let mut daemon = command
        .spawn()
        .map_err(|error| format!("spawn real snapshots daemon: {error}"))?;
    let stdin_control = match mode {
        DaemonMode::Socket => None,
        DaemonMode::Stdin => Some((
            daemon
                .stdin
                .take()
                .ok_or_else(|| "stdin-mode daemon did not expose child stdin".to_string())?,
            daemon
                .stdout
                .take()
                .ok_or_else(|| "stdin-mode daemon did not expose child stdout".to_string())?,
        )),
    };
    let mut cleanup = EmergencyCleanup::new(
        daemon,
        vec![
            paths.daemon_socket.clone(),
            paths.daemon_pid.clone(),
            paths.fuse_control.clone(),
            paths.interpose_socket.clone(),
        ],
    )?;
    let daemon_pid = cleanup.daemon_pid();
    log.append(format!(
        "daemon-spawned mode={} pid={daemon_pid}",
        mode.label()
    ))?;

    let mut control = match stdin_control {
        Some((input, output)) => TestControl::Stdin { input, output },
        None => TestControl::Socket(
            DaemonClient::with_socket_path(&paths.daemon_socket)
                .with_io_timeout(Duration::from_secs(5)),
        ),
    };
    if mode == DaemonMode::Socket {
        let TestControl::Socket(client) = &control else {
            return Err("socket-mode daemon has no socket control channel".to_string());
        };
        wait_for_daemon_ready(&mut cleanup, client, &paths.daemon_socket)?;
    } else {
        wait_until(STARTUP_TIMEOUT, "stdin daemon PID file", || {
            cleanup.ensure_daemon_running("waiting for stdin startup")?;
            Ok(paths.daemon_pid.exists())
        })?;
        control.ping().map_err(|error| format!("stdin daemon startup ping: {error}"))?;
    }
    require(
        read_pid(&paths.daemon_pid)? == daemon_pid,
        format!(
            "daemon PID file {} did not contain {daemon_pid}",
            paths.daemon_pid.display()
        ),
    )?;

    // SAFETY: geteuid/getegid have no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    let fuse_status = control.mount_fuse(AgentHarborFsFuseMountRequest {
        mount_point: path_bytes(&paths.fuse_mount),
        uid,
        gid,
        allow_other: false,
        allow_root: true,
        auto_unmount: false,
        writeback_cache: false,
        mount_timeout_ms: 5_000,
        backstore: AgentHarborFsFuseBackstore::InMemory(Vec::new()),
        materialization_mode: AgentHarborFsMaterializationMode::default(),
    })?;
    require(
        AgentHarborFsFuseState::from_code(fuse_status.state) == AgentHarborFsFuseState::Running,
        format!("fake FUSE transport did not reach Running: {fuse_status:?}"),
    )?;
    let fuse_pid = cleanup.track_transport(fuse_status.pid)?;
    require(
        decoded_path(fuse_status.runtime_dir, "FUSE runtime path")? == paths.fuse_runtime,
        "FUSE status reported a different runtime directory",
    )?;
    require(
        read_pid(&paths.fuse_runtime.join("agentharborfs-fuse-host.pid"))? == fuse_pid,
        "FUSE PID file did not match the supervised process",
    )?;
    require(
        paths.fuse_control.exists(),
        "fake FUSE control marker was not created",
    )?;
    require(
        process_exists(fuse_pid)?,
        "fake FUSE transport exited before shutdown",
    )?;
    let fuse_descendant_pid = read_pid(&paths.fuse_descendant_pid)?;
    require(
        fuse_descendant_pid != fuse_pid,
        "fake FUSE descendant reused its supervisor PID",
    )?;
    require(
        process_exists(fuse_descendant_pid)?,
        "fake FUSE TERM-ignoring descendant exited before shutdown",
    )?;
    log.append(format!(
        "fuse-running pid={fuse_pid} descendant={fuse_descendant_pid}"
    ))?;

    let interpose_status = control
        .mount_interpose(
            AgentHarborFsInterposeMountRequest {
                repo_root: path_bytes(&paths.interpose_repo),
                uid,
                gid,
                mount_timeout_ms: 5_000,
            },
            AgentHarborFsInterposeMountHints {
                socket_path: path_bytes(&paths.interpose_socket),
                runtime_dir: path_bytes(&paths.interpose_runtime),
            },
        )
        .map_err(|error| format!("mount fake interpose transport: {error}"))?;
    require(
        AgentHarborFsFuseState::from_code(interpose_status.state)
            == AgentHarborFsFuseState::Running,
        format!("fake interpose transport did not reach Running: {interpose_status:?}"),
    )?;
    let interpose_pid = cleanup.track_transport(interpose_status.pid)?;
    require(
        decoded_path(interpose_status.socket_path, "interpose socket path")?
            == paths.interpose_socket,
        "interpose status did not report the hinted socket",
    )?;
    let backstore = decoded_path(interpose_status.backstore_root, "interpose backstore path")?;
    require(backstore.exists(), "interpose backstore was not created")?;
    require(
        read_pid(&paths.interpose_runtime.join("agentharborfs-daemon.pid"))? == interpose_pid,
        "interpose PID file did not match the supervised process",
    )?;
    require(
        paths.interpose_socket.exists(),
        "fake interpose socket was not created",
    )?;
    require(
        process_exists(interpose_pid)?,
        "fake interpose transport exited before shutdown",
    )?;
    let interpose_descendant_pid = read_pid(&paths.interpose_descendant_pid)?;
    require(
        interpose_descendant_pid != interpose_pid,
        "fake interpose descendant reused its supervisor PID",
    )?;
    require(
        process_exists(interpose_descendant_pid)?,
        "fake interpose TERM-ignoring descendant exited before shutdown",
    )?;
    log.append(format!(
        "interpose-running pid={interpose_pid} descendant={interpose_descendant_pid} backstore={}",
        backstore.display()
    ))?;

    // Socket mode leaves a connection with no length prefix so shutdown must
    // cancel an idle handler. Stdin mode leaves the processing loop blocked on
    // its next frame header. In both cases a final ping proves that the daemon
    // reached that idle state while still serving requests.
    let mut idle_connection = match mode {
        DaemonMode::Socket => {
            let connection = UnixStream::connect(&paths.daemon_socket)
                .map_err(|error| format!("open idle daemon connection: {error}"))?;
            connection
                .set_read_timeout(Some(Duration::from_secs(1)))
                .map_err(|error| format!("set idle connection read timeout: {error}"))?;
            thread::sleep(Duration::from_millis(100));
            control
                .ping()
                .map_err(|error| format!("ping behind idle preconnected socket: {error}"))?;
            log.append("idle socket connection accepted; later ping completed")?;
            Some(connection)
        }
        DaemonMode::Stdin => {
            control
                .ping()
                .map_err(|error| format!("ping before idle stdin wait: {error}"))?;
            log.append("stdin processing loop entered its next idle frame-header read")?;
            None
        }
    };

    if exercise_sighup {
        send_signal(daemon_pid, libc::SIGHUP)?;
        thread::sleep(Duration::from_millis(250));
        cleanup.ensure_daemon_running("checking SIGHUP survival")?;
        control
            .ping()
            .map_err(|error| format!("daemon stopped serving after ignored SIGHUP: {error}"))?;
        require(
            process_exists(fuse_pid)?,
            "SIGHUP stopped the FUSE transport",
        )?;
        require(
            process_exists(interpose_pid)?,
            "SIGHUP stopped the interpose transport",
        )?;
        require(
            paths.fuse_control.exists(),
            "SIGHUP removed the FUSE control marker",
        )?;
        require(
            paths.interpose_socket.exists(),
            "SIGHUP removed the interpose socket",
        )?;
        log.append("SIGHUP ignored; daemon and both transports remained responsive")?;
    }

    let shutdown_started = Instant::now();
    send_signal(daemon_pid, signal)?;
    let daemon_status = cleanup.wait_for_daemon_exit(SHUTDOWN_TIMEOUT)?;
    let shutdown_elapsed = shutdown_started.elapsed();
    log.append(format!(
        "daemon-exited status={daemon_status} elapsed={shutdown_elapsed:?}"
    ))?;
    require(
        daemon_status.success(),
        format!("signal-driven daemon shutdown failed with {daemon_status}"),
    )?;

    wait_until(PROCESS_EXIT_TIMEOUT, "FUSE transport process exit", || {
        process_exists(fuse_pid).map(|exists| !exists)
    })?;
    wait_until(
        PROCESS_EXIT_TIMEOUT,
        "interpose transport process exit",
        || process_exists(interpose_pid).map(|exists| !exists),
    )?;
    wait_until(
        PROCESS_EXIT_TIMEOUT,
        "FUSE TERM-ignoring descendant exit",
        || process_exists(fuse_descendant_pid).map(|exists| !exists),
    )?;
    wait_until(
        PROCESS_EXIT_TIMEOUT,
        "interpose TERM-ignoring descendant exit",
        || process_exists(interpose_descendant_pid).map(|exists| !exists),
    )?;
    let fuse_process_group = libc::pid_t::try_from(fuse_pid)
        .map_err(|_| format!("FUSE PID {fuse_pid} does not fit pid_t"))?;
    let interpose_process_group = libc::pid_t::try_from(interpose_pid)
        .map_err(|_| format!("interpose PID {interpose_pid} does not fit pid_t"))?;
    for (description, process_group) in [
        ("daemon process group exit", cleanup.process_group),
        ("FUSE transport process group exit", fuse_process_group),
        (
            "interpose transport process group exit",
            interpose_process_group,
        ),
    ] {
        wait_until(PROCESS_EXIT_TIMEOUT, description, || {
            process_group_exists(process_group).map(|exists| !exists)
        })?;
    }

    if let Some(connection) = idle_connection.as_mut() {
        let mut byte = [0_u8; 1];
        match connection.read(&mut byte) {
            Ok(0) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::NotConnected
                ) => {}
            Ok(count) => {
                return Err(format!(
                    "idle connection received {count} unexpected bytes after daemon exit"
                ));
            }
            Err(error) => {
                return Err(format!(
                    "idle connection was not closed after daemon exit: {error}"
                ));
            }
        }
    }

    for absent in [
        &paths.daemon_socket,
        &paths.daemon_pid,
        &paths.fuse_control,
        &paths.fuse_runtime.join("agentharborfs-fuse-host.pid"),
        &paths.fuse_runtime.join("mountpoint"),
        &paths.fuse_descendant_pid,
        &paths.interpose_socket,
        &paths.interpose_runtime.join("agentharborfs-daemon.pid"),
        &paths.interpose_descendant_pid,
        &backstore,
    ] {
        require(
            !absent.exists(),
            format!("shutdown left transient state at {}", absent.display()),
        )?;
    }
    require(
        paths.fuse_stopped.exists(),
        "FUSE transport did not handle SIGTERM",
    )?;
    require(
        paths.interpose_stopped.exists(),
        "interpose transport did not handle SIGTERM",
    )?;
    require(
        directory_entries(&paths.fuse_mount.join(".agentharborfs"))?.is_empty(),
        "FUSE control directory retained unexpected state",
    )?;

    let fuse_entries = directory_entries(&paths.fuse_runtime)?;
    require(
        fuse_entries
            == vec![
                "agentharborfs-fuse-host.log".to_string(),
                "fs-config.json".to_string(),
                "status.json".to_string(),
            ],
        format!("unexpected persistent FUSE runtime entries: {fuse_entries:?}"),
    )?;
    let interpose_entries = directory_entries(&paths.interpose_runtime)?;
    require(
        interpose_entries == vec!["repo.json".to_string(), "status.json".to_string()],
        format!("unexpected persistent interpose runtime entries: {interpose_entries:?}"),
    )?;

    let fuse_status_text = std::fs::read_to_string(paths.fuse_runtime.join("status.json"))
        .map_err(|error| format!("read final FUSE status: {error}"))?;
    let interpose_status_text =
        std::fs::read_to_string(paths.interpose_runtime.join("status.json"))
            .map_err(|error| format!("read final interpose status: {error}"))?;
    require(
        fuse_status_text.contains("unmounted"),
        format!("FUSE status did not persist unmounted state: {fuse_status_text}"),
    )?;
    require(
        interpose_status_text.contains("unmounted"),
        format!("interpose status did not persist unmounted state: {interpose_status_text}"),
    )?;

    log.append_artifact(
        "FUSE host output",
        &paths.fuse_runtime.join("agentharborfs-fuse-host.log"),
    )?;
    log.append_artifact("FUSE status", &paths.fuse_runtime.join("status.json"))?;
    log.append_artifact(
        "interpose status",
        &paths.interpose_runtime.join("status.json"),
    )?;
    log.append(format!(
        "cleanup-complete daemon={daemon_pid} fuse={fuse_pid}/{fuse_descendant_pid} interpose={interpose_pid}/{interpose_descendant_pid}"
    ))?;
    cleanup.disarm();
    Ok(())
}

fn execute_test(test_name: &str, mode: DaemonMode, signal: libc::c_int, exercise_sighup: bool) {
    let mut log = TestLog::create(test_name).expect("create unique full-output test log");
    if let Err(error) = run_signal_case(&mut log, mode, signal, exercise_sighup) {
        let _ = log.append(format!("FAILED: {error}"));
        let size = std::fs::metadata(&log.path).map(|metadata| metadata.len()).unwrap_or_default();
        panic!(
            "{error}\nfull test output: {} ({size} bytes)",
            log.path.display()
        );
    }
}

/// SIGHUP must leave the socket server and both managed transports alive;
/// SIGTERM must then clean them up even with an idle client handler.
#[test]
fn sighup_survives_and_sigterm_cleans_managed_transports() {
    execute_test(
        "sighup-survives-and-sigterm-cleans-managed-transports",
        DaemonMode::Socket,
        libc::SIGTERM,
        true,
    );
}

/// SIGINT follows the same complete, bounded cleanup path as SIGTERM.
#[test]
fn sigint_cleans_managed_transports_with_idle_client() {
    execute_test(
        "sigint-cleans-managed-transports-with-idle-client",
        DaemonMode::Socket,
        libc::SIGINT,
        false,
    );
}

/// Stdin mode uses the same pinned signal loop and complete transport cleanup
/// as socket mode. SIGHUP must not drop its frame reader; SIGTERM must stop the
/// managed process groups while stdin remains open and idle.
#[test]
fn stdin_sighup_survives_and_sigterm_cleans_managed_transports() {
    execute_test(
        "stdin-sighup-survives-and-sigterm-cleans-managed-transports",
        DaemonMode::Stdin,
        libc::SIGTERM,
        true,
    );
}
