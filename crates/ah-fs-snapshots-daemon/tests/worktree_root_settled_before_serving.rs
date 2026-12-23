// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon settles the worktree root its paths derive from before it
//! serves: whatever happens to its working directory afterwards, serving a
//! request starts no process to find that root, and the paths it answers with
//! stay in the namespace it started in (SEC-720).
//!
//! Each case launches the real daemon binary in dev mode with a stand-in
//! `git` first on its `PATH`. The stand-in answers `rev-parse --show-toplevel`
//! as git would for a worktree rooted at its working directory, and records
//! every run, with whether the daemon held the descriptor the test sends with
//! its request at that moment (read from `/proc/<daemon>/fd`). The request is
//! `StatusAgentHarborFsFuse` with no mount, whose answer names the default
//! FUSE runtime directory, a path that derives from the worktree root. The
//! cases change the working directory under the daemon in the two ways a
//! long-lived daemon can meet: renamed after it started, and removed before
//! it started; and they serve over the socket and over stdin.

#![cfg(target_os = "linux")]

use ah_domain_types::workspace::workspace_identifier;
use ah_domain_types::{BUILD_CHANNEL, BuildChannel};
use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_fs_snapshots_daemon::types::{Request, Response};
use ssz::{Decode, Encode};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type TestResult<T = ()> = Result<T, String>;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(25);

/// The stand-in `git`. `STUB_GIT_LOG` and `STUB_GIT_MARKER` come from the
/// daemon's environment, which its children inherit; `$PPID` is the daemon,
/// which starts the stand-in directly. Like git, it has no answer in a
/// working directory that is gone (where `pwd -P` can print nothing and
/// still succeed).
const STAND_IN_GIT: &str = r#"#!/bin/sh
held=no
for fd in /proc/"$PPID"/fd/*; do
  if [ "$fd" -ef "$STUB_GIT_MARKER" ]; then
    held=yes
  fi
done
printf 'run held=%s args=%s\n' "$held" "$*" >>"$STUB_GIT_LOG"
root=$(pwd -P 2>/dev/null) || root=
if [ "$*" = "rev-parse --show-toplevel" ] && [ -n "$root" ] && [ -d "$root" ]; then
  printf '%s\n' "$root"
  exit 0
fi
echo "fatal: not a git repository" >&2
exit 128
"#;

#[test]
fn contain_fd_a_request_never_resolves_the_worktree_root_after_a_rename() {
    run_case(
        "contain_fd_a_request_never_resolves_the_worktree_root_after_a_rename",
        |case| case.over_socket(WorkingDirectory::RenamedAfterStart),
    );
}

#[test]
fn contain_fd_a_request_never_resolves_the_worktree_root_of_a_removed_directory() {
    run_case(
        "contain_fd_a_request_never_resolves_the_worktree_root_of_a_removed_directory",
        |case| case.over_socket(WorkingDirectory::RemovedBeforeStart),
    );
}

#[test]
fn contain_fd_stdin_mode_settles_the_worktree_root_before_its_first_request() {
    run_case(
        "contain_fd_stdin_mode_settles_the_worktree_root_before_its_first_request",
        Case::over_stdin,
    );
}

/// What the case does to the daemon's working directory.
#[derive(Clone, Copy, Debug)]
enum WorkingDirectory {
    /// Started in `work-a`, which is renamed to `work-b` once the daemon
    /// serves: the root it settled is `work-a`.
    RenamedAfterStart,
    /// Started in a directory removed between `fork` and `exec`: there is
    /// no root to settle.
    RemovedBeforeStart,
}

/// Run one case with its own log, skipping where no worktree root is ever
/// resolved, and fail with the log's path and size.
fn run_case(name: &str, body: impl FnOnce(&mut Case) -> TestResult) {
    let mut log = TestLog::create(name).unwrap_or_else(|error| panic!("{error}"));
    let result = if BUILD_CHANNEL == BuildChannel::Dev {
        Case::new(&mut log).and_then(|mut case| {
            let outcome = body(&mut case);
            case.finish(&mut log, outcome)
        })
    } else {
        // A release build never resolves a worktree root, so there is
        // nothing to settle (`dev_mode_applies`).
        log.append(format!(
            "skipped: build channel {BUILD_CHANNEL} resolves no worktree root"
        ))
    };
    if let Err(error) = result {
        let _ = log.append(format!("FAILED: {error}"));
        let size = std::fs::metadata(&log.path).map(|metadata| metadata.len()).unwrap_or(0);
        panic!("{error}\nlog: {} ({size} bytes)", log.path.display());
    }
}

/// One daemon under test, in its own temporary directory.
struct Case {
    _temp: tempfile::TempDir,
    root: PathBuf,
    socket: PathBuf,
    /// The stand-in's record of its runs.
    runs: PathBuf,
    /// The file whose descriptor the socket cases send with their request.
    marker: PathBuf,
    /// The daemon's stderr (and, over the socket, stdout).
    daemon_log: PathBuf,
    daemon: Option<Daemon>,
}

impl Case {
    fn new(log: &mut TestLog) -> TestResult<Self> {
        let temp = tempfile::tempdir().map_err(|error| format!("create temp dir: {error}"))?;
        // Canonical, so the root the stand-in answers with (`pwd -P`) is the
        // path the expected namespace is computed from.
        let root = temp
            .path()
            .canonicalize()
            .map_err(|error| format!("canonicalize {}: {error}", temp.path().display()))?;
        for directory in ["bin", "work-a", "xdg", "logs", "run/agentharborfsd"] {
            let directory = root.join(directory);
            std::fs::create_dir_all(&directory)
                .map_err(|error| format!("create {}: {error}", directory.display()))?;
        }
        let git = root.join("bin/git");
        std::fs::write(&git, STAND_IN_GIT)
            .map_err(|error| format!("write {}: {error}", git.display()))?;
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("chmod {}: {error}", git.display()))?;
        let marker = root.join("marker");
        File::create(&marker).map_err(|error| format!("create {}: {error}", marker.display()))?;
        let case = Self {
            socket: root.join("daemon.sock"),
            runs: root.join("git-runs.log"),
            daemon_log: root.join("daemon.log"),
            marker,
            root,
            _temp: temp,
            daemon: None,
        };
        log.append(format!("case root {}", case.root.display()))?;
        Ok(case)
    }

    /// Socket mode: settle at startup, then a request that carries a
    /// descriptor and whose answer derives from the root.
    fn over_socket(&mut self, working_directory: WorkingDirectory) -> TestResult {
        let start_in = self.root.join("work-a");
        let mut command = self.daemon_command(&start_in)?;
        command.stdout(Stdio::from(self.daemon_log_writer()?));
        if let WorkingDirectory::RemovedBeforeStart = working_directory {
            remove_working_directory_before_exec(&mut command, &start_in)?;
        }
        self.spawn(command)?;

        let client = DaemonClient::with_socket_path(&self.socket).with_io_timeout(REQUEST_TIMEOUT);
        self.wait_until_serving(|| client.ping().map_err(|error| error.to_string()))?;
        let runs_before = self.settled_runs()?;

        let expected_namespace = match working_directory {
            WorkingDirectory::RenamedAfterStart => {
                self.rename_working_directory()?;
                Some(workspace_identifier(&start_in))
            }
            WorkingDirectory::RemovedBeforeStart => None,
        };
        let marker = File::open(&self.marker)
            .map_err(|error| format!("open {}: {error}", self.marker.display()))?;
        let response = client
            .send_request_with_fds(
                Request::status_agentharborfs_fuse(Vec::new()),
                &[marker.as_raw_fd()],
            )
            .map_err(|error| format!("FUSE status request: {error}"))?;
        drop(marker);

        self.check_no_run_while_serving(&runs_before)?;
        self.check_runtime_dir(response, expected_namespace.as_deref())
    }

    /// Stdin mode: the same guarantee for requests read from stdin.
    fn over_stdin(&mut self) -> TestResult {
        let start_in = self.root.join("work-a");
        let mut command = self.daemon_command(&start_in)?;
        command.arg("--stdin-mode").stdin(Stdio::piped()).stdout(Stdio::piped());
        self.spawn(command)?;
        let daemon = self.daemon.as_mut().ok_or("daemon was not started")?;
        let mut input = daemon.child.stdin.take().ok_or("stdin-mode daemon has no stdin pipe")?;
        let mut output =
            daemon.child.stdout.take().ok_or("stdin-mode daemon has no stdout pipe")?;

        match send_over_stdin(&mut input, &mut output, Request::Ping(Vec::new()))? {
            Response::Success(_) => {}
            response => return Err(format!("unexpected ping response: {response:?}")),
        }
        let runs_before = self.settled_runs()?;

        self.rename_working_directory()?;
        let response = send_over_stdin(
            &mut input,
            &mut output,
            Request::status_agentharborfs_fuse(Vec::new()),
        )?;

        self.check_no_run_while_serving(&runs_before)?;
        self.check_runtime_dir(response, Some(&workspace_identifier(&start_in)))
    }

    /// The daemon, in dev mode, with the stand-in first on its `PATH` and
    /// every location it resolves inside the case's directory.
    fn daemon_command(&self, working_directory: &Path) -> TestResult<Command> {
        let mut search_path = self.root.join("bin").into_os_string();
        if let Some(inherited) = std::env::var_os("PATH").filter(|path| !path.is_empty()) {
            search_path.push(":");
            search_path.push(inherited);
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah-fs-snapshots-daemon"));
        command
            .arg("--socket-path")
            .arg(&self.socket)
            .arg("--unrestricted")
            .arg("--log-level")
            .arg("debug")
            .current_dir(working_directory)
            .env("PATH", search_path)
            .env("AH_DEV_MODE", "1")
            .env("XDG_RUNTIME_DIR", self.root.join("xdg"))
            .env("AH_FS_SNAPSHOTS_LOG_DIR", self.root.join("logs"))
            .env(
                "AGENTHARBORFSD_USER_ROOT",
                self.root.join("run/agentharborfsd"),
            )
            .env("STUB_GIT_LOG", &self.runs)
            .env("STUB_GIT_MARKER", &self.marker)
            // Each of these would name a path the root is not asked for.
            .env_remove("AGENTHARBORFS_FUSE_RUNTIME_DIR")
            .env_remove("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
            .env_remove("LISTEN_FDS")
            .env_remove("LISTEN_FDNAMES")
            .env_remove("LISTEN_PID")
            .stderr(Stdio::from(self.daemon_log_writer()?))
            .process_group(0);
        Ok(command)
    }

    fn daemon_log_writer(&self) -> TestResult<File> {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.daemon_log)
            .map_err(|error| format!("open {}: {error}", self.daemon_log.display()))
    }

    fn spawn(&mut self, mut command: Command) -> TestResult {
        let child = command.spawn().map_err(|error| format!("spawn the daemon: {error}"))?;
        self.daemon = Some(Daemon { child });
        Ok(())
    }

    /// Wait until `ping` succeeds: the daemon has read a request, so it is
    /// past the point where it settles.
    fn wait_until_serving(&mut self, mut ping: impl FnMut() -> TestResult) -> TestResult {
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        loop {
            self.ensure_running()?;
            let error = if self.socket.exists() {
                match ping() {
                    Ok(()) => return Ok(()),
                    Err(error) => error,
                }
            } else {
                "socket not bound yet".to_string()
            };
            if Instant::now() >= deadline {
                return Err(format!(
                    "the daemon did not serve within {STARTUP_TIMEOUT:?}: {error}"
                ));
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn ensure_running(&mut self) -> TestResult {
        let daemon = self.daemon.as_mut().ok_or("daemon was not started")?;
        match daemon.child.try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(status)) => Err(format!("the daemon exited with {status}")),
            Err(error) => Err(format!("inspect the daemon: {error}")),
        }
    }

    /// The stand-in's runs once the daemon serves: at least one, or the
    /// daemon served before it settled its root (and the checks after the
    /// request would prove nothing).
    fn settled_runs(&self) -> TestResult<Vec<String>> {
        let runs = self.runs()?;
        if runs.is_empty() {
            return Err(
                "the daemon served a request before it resolved its worktree root: \
                 the stand-in git never ran"
                    .to_string(),
            );
        }
        if let Some(held) = runs.iter().find(|run| run.contains("held=yes")) {
            return Err(format!(
                "the stand-in git ran while the daemon held the test's descriptor \
                 before any request carried it: {held}"
            ));
        }
        Ok(runs)
    }

    fn runs(&self) -> TestResult<Vec<String>> {
        match std::fs::read_to_string(&self.runs) {
            Ok(contents) => Ok(contents.lines().map(str::to_owned).collect()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(format!("read {}: {error}", self.runs.display())),
        }
    }

    fn rename_working_directory(&self) -> TestResult {
        let (from, to) = (self.root.join("work-a"), self.root.join("work-b"));
        std::fs::rename(&from, &to)
            .map_err(|error| format!("rename {} to {}: {error}", from.display(), to.display()))
    }

    /// No process was started for the root while the request was served, and
    /// none while the daemon held the descriptor the request carried.
    fn check_no_run_while_serving(&mut self, runs_before: &[String]) -> TestResult {
        self.ensure_running()?;
        let runs = self.runs()?;
        let during = runs.get(runs_before.len()..).unwrap_or_default();
        if let Some(held) = during.iter().find(|run| run.contains("held=yes")) {
            return Err(format!(
                "a process was started to resolve the worktree root while the daemon \
                 held a descriptor a client sent: {held}"
            ));
        }
        if !during.is_empty() {
            return Err(format!(
                "serving a request started a process to resolve the worktree root: {during:?}"
            ));
        }
        Ok(())
    }

    /// The answer derives from the settled root: the namespace the daemon
    /// started in, or none where there was no root to settle.
    fn check_runtime_dir(&self, response: Response, namespace: Option<&str>) -> TestResult {
        let Response::AgentHarborFsFuseStatus(status) = response else {
            return Err(format!("unexpected FUSE status response: {response:?}"));
        };
        let base = self.root.join("xdg/agentharborfsd");
        let expected = match namespace {
            Some(namespace) => base.join(namespace),
            None => base,
        }
        .join("fuse-runtime");
        let actual = PathBuf::from(String::from_utf8_lossy(&status.runtime_dir).into_owned());
        if actual != expected {
            return Err(format!(
                "the FUSE runtime directory is {}, not {} from the settled root",
                actual.display(),
                expected.display()
            ));
        }
        Ok(())
    }

    /// Stop the daemon, and keep its log and the stand-in's runs in the
    /// test's log.
    fn finish(mut self, log: &mut TestLog, outcome: TestResult) -> TestResult {
        if let Some(mut daemon) = self.daemon.take() {
            daemon.stop();
        }
        for (label, path) in [
            ("stand-in git runs", &self.runs),
            ("daemon log", &self.daemon_log),
        ] {
            match std::fs::read_to_string(path) {
                Ok(contents) => log.append(format!("--- {label} ---\n{contents}"))?,
                Err(error) => log.append(format!("--- {label}: {error} ---"))?,
            }
        }
        outcome
    }
}

/// The daemon process, killed with its process group if a case ends early.
struct Daemon {
    child: Child,
}

impl Daemon {
    fn stop(&mut self) {
        if let Ok(group) = libc::pid_t::try_from(self.child.id()) {
            // SAFETY: the daemon leads a process group of its own
            // (`process_group(0)`, kept by its `setsid`); a negative pid
            // signals only that group.
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Remove the daemon's working directory in the child, after `Command`
/// changed into it and before `exec`.
fn remove_working_directory_before_exec(command: &mut Command, directory: &Path) -> TestResult {
    let directory = CString::new(directory.as_os_str().as_bytes())
        .map_err(|error| format!("{} as a C string: {error}", directory.display()))?;
    // SAFETY: the closure makes one async-signal-safe call (`rmdir`) on a
    // string allocated before the fork.
    unsafe {
        command.pre_exec(move || {
            if libc::rmdir(directory.as_ptr()) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    Ok(())
}

/// One request over the stdin protocol: `[4-byte BE length][SSZ bytes]`
/// each way.
fn send_over_stdin(
    input: &mut ChildStdin,
    output: &mut ChildStdout,
    request: Request,
) -> TestResult<Response> {
    let request = request.as_ssz_bytes();
    let length = u32::try_from(request.len()).map_err(|_| "request too long".to_string())?;
    input
        .write_all(&length.to_be_bytes())
        .and_then(|()| input.write_all(&request))
        .and_then(|()| input.flush())
        .map_err(|error| format!("write a request to the daemon's stdin: {error}"))?;
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let mut length = [0_u8; 4];
    read_exact_until(output, &mut length, deadline)?;
    let mut response = vec![0_u8; u32::from_be_bytes(length) as usize];
    read_exact_until(output, &mut response, deadline)?;
    Response::from_ssz_bytes(&response).map_err(|error| format!("decode a response: {error:?}"))
}

/// `read_exact` that gives up at `deadline`, so a daemon that never answers
/// fails the case instead of hanging it.
fn read_exact_until(output: &mut ChildStdout, buffer: &mut [u8], deadline: Instant) -> TestResult {
    let mut filled = 0;
    while filled < buffer.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "no response on the daemon's stdout within {REQUEST_TIMEOUT:?}"
            ));
        }
        let mut descriptor = libc::pollfd {
            fd: output.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout = libc::c_int::try_from(remaining.as_millis()).unwrap_or(libc::c_int::MAX);
        // SAFETY: one initialized pollfd, not retained past the call.
        let ready = unsafe { libc::poll(&mut descriptor, 1, timeout) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("poll the daemon's stdout: {error}"));
        }
        if ready == 0 {
            continue;
        }
        match output.read(&mut buffer[filled..]) {
            Ok(0) => return Err("the daemon closed its stdout".to_string()),
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(format!("read the daemon's stdout: {error}")),
        }
    }
    Ok(())
}

/// The test's own log, unique per run, under `target/test-logs`.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn create(test_name: &str) -> TestResult<Self> {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .ok_or("the crate's manifest directory has no repository root")?
            .join("target/test-logs/ah-fs-snapshots-daemon");
        std::fs::create_dir_all(&directory)
            .map_err(|error| format!("create {}: {error}", directory.display()))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| format!("system clock before the epoch: {error}"))?
            .as_nanos();
        let path = directory.join(format!("{test_name}-{}-{nanos}.log", std::process::id()));
        let file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&path)
            .map_err(|error| format!("create {}: {error}", path.display()))?;
        Ok(Self { path, file })
    }

    fn append(&mut self, message: impl AsRef<str>) -> TestResult {
        writeln!(self.file, "{}", message.as_ref())
            .map_err(|error| format!("write {}: {error}", self.path.display()))
    }
}
