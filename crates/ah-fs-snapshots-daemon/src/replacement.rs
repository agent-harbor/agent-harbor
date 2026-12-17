// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Idle re-exec: how the daemon replaces its own image under OpenRC.
//!
//! OpenRC has no socket activation, so the idle exit that hot-upgrades the
//! daemon under systemd would leave clients with nothing to connect to, and
//! `supervise-daemon` restarts the service after any exit. Instead, after an
//! upgrade request (SIGHUP, sent by `rc-service ah-fs-snapshots-daemon
//! upgrade`) and at the first moment it has no live work, the daemon
//! `execve`s the service's stable launcher with its own arguments. The
//! process ID and the listening socket survive the exec, so the supervisor
//! sees nothing and no connection is refused: connections that arrive during
//! the exec wait in the listener's kernel backlog.
//!
//! This module holds the pieces that do not depend on the server loop:
//!
//! - [`ReplacementRequest`], the flag SIGHUP sets and the server loop reads;
//! - [`ReplacementReporter`], [`ReplacementStatus`] and the status file, how
//!   a request that live work holds past `--replacement-deadline` is reported
//!   (the "Deadline" rule);
//! - [`validate_replace_via`], the trust check on `--replace-via`;
//! - [`adopt_inherited_listener`], the next image's intake of the listener;
//! - [`prepare_descriptors`], [`restore_listener`], [`reexec_environment`],
//!   [`probe_launcher`] and [`exec_launcher`], the steps of the exec itself.
//!
//! Specification: `specs/Daemon-Hot-Upgrades.md`, "Under OpenRC: idle
//! re-exec". The OpenRC side is `packaging/openrc/ah-fs-snapshots-daemon`.

use std::ffi::{OsStr, OsString};
// `FromRawFd` serves `adopt_inherited_listener` and the tests, both Linux only.
#[cfg(target_os = "linux")]
use std::os::fd::FromRawFd;
use std::os::fd::{OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

/// Names the inherited listening descriptor to the next image.
pub const LISTEN_FD_ENV: &str = "AH_FS_SNAPSHOTS_DAEMON_LISTEN_FD";
/// The process ID of the image that set [`LISTEN_FD_ENV`]. The next image
/// adopts the descriptor only when this is its own PID, so the variables are
/// inert in any child that inherits them.
pub const LISTEN_PID_ENV: &str = "AH_FS_SNAPSHOTS_DAEMON_LISTEN_PID";
/// The replaced image's version, logged by the next image at start.
pub const REPLACED_VERSION_ENV: &str = "AH_FS_SNAPSHOTS_DAEMON_REPLACED_VERSION";

/// How long the `--version` probe of the launcher may run.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long live work may hold a request before it is overdue, unless
/// `--replacement-deadline` says otherwise: the system's own bound for
/// unattended work (the per-user daemon's idle timeout, the ZFS builder lease
/// and the automation-session idle cap are all 24 hours), so an ordinary long
/// agent session does not trip it. Decided by Zahary Karadjov, 2026-11-25
/// (IS-M6 Q3 D1).
pub const DEFAULT_REPLACEMENT_DEADLINE: Duration = Duration::from_secs(24 * 60 * 60);

/// How often `replacement_overdue` is logged again while a request stays
/// overdue.
pub const OVERDUE_REPEAT: Duration = Duration::from_secs(24 * 60 * 60);

/// The status file's name, in the directory of the daemon's socket
/// (`/run/agentharborfsd/replacement-status.json` under the services).
pub const STATUS_FILE_NAME: &str = "replacement-status.json";

/// The status file's mode: the owner (root) writes it, the socket's group
/// (`agent-harbor`) reads it.
pub const STATUS_FILE_MODE: u32 = 0o640;

/// A pending request to replace the daemon's image.
///
/// SIGHUP calls [`Self::request`]; the server loop waits on
/// [`Self::notified`] and polls [`Self::is_pending`]. Requests coalesce:
/// any number of signals before the replacement is one request, because the
/// launcher resolves the activated payload only when it runs.
#[derive(Clone, Debug, Default)]
pub struct ReplacementRequest {
    pending: Arc<AtomicBool>,
    notify: Arc<Notify>,
    /// When the pending request was first made, for the log of how long
    /// live work held it, and the wall-clock time of the same moment, for
    /// the status file.
    requested_at: Arc<std::sync::Mutex<Option<(std::time::Instant, SystemTime)>>>,
}

impl ReplacementRequest {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask for a replacement at the first moment without live work.
    pub fn request(&self) {
        if let Ok(mut requested_at) = self.requested_at.lock() {
            requested_at.get_or_insert_with(|| (std::time::Instant::now(), SystemTime::now()));
        }
        self.pending.store(true, Ordering::Release);
        // `notify_one` stores a permit when no task is waiting, so a request
        // that arrives between two polls of the server loop is not lost.
        self.notify.notify_one();
    }

    pub fn is_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    /// Forget the request: after a failed replacement, the next SIGHUP
    /// retries.
    pub fn clear(&self) {
        self.pending.store(false, Ordering::Release);
        if let Ok(mut requested_at) = self.requested_at.lock() {
            *requested_at = None;
        }
    }

    /// How long the pending request has waited (zero when none is pending).
    pub fn waited(&self) -> Duration {
        self.requested_at
            .lock()
            .ok()
            .and_then(|requested_at| requested_at.map(|(at, _)| at.elapsed()))
            .unwrap_or_default()
    }

    /// The wall-clock time the pending request was first made.
    pub fn requested_at(&self) -> Option<SystemTime> {
        self.requested_at
            .lock()
            .ok()
            .and_then(|requested_at| requested_at.map(|(_, wall)| wall))
    }

    /// Resolves after [`Self::request`] has been called (possibly before this
    /// future was created).
    pub async fn notified(&self) {
        self.notify.notified().await;
    }
}

/// One kind of live work and how many of it hold a replacement.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LiveWork {
    /// What it is, in words: `client connection`, `AgentHarborFS FUSE mount
    /// host`, and so on.
    pub kind: String,
    pub count: u64,
}

impl LiveWork {
    pub fn new(kind: impl Into<String>, count: usize) -> Self {
        Self {
            kind: kind.into(),
            count: count as u64,
        }
    }

    /// `kind (count), ...`, for log lines and the status file.
    pub fn describe(live_work: &[LiveWork]) -> String {
        live_work
            .iter()
            .map(|work| format!("{} ({})", work.kind, work.count))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The state of a replacement the daemon has not made yet.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReplacementState {
    /// Live work holds the request, and the deadline has not passed.
    Pending,
    /// Live work has held the request for longer than the deadline.
    Overdue,
    /// The last replacement failed (its probe or `execve`); the old image
    /// keeps serving and the next request retries.
    Failed,
}

impl ReplacementState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Overdue => "overdue",
            Self::Failed => "failed",
        }
    }
}

/// What the status file holds: the replacement state and the fields the
/// `replacement_overdue` log line names (specs/Daemon-Hot-Upgrades.md, "Under
/// OpenRC: idle re-exec", "Deadline"). `ah health`, `rc-service
/// ah-fs-snapshots-daemon upgrade` and the Alpine installer read it. The
/// file is compact JSON, one object, so the shell readers can match
/// `"state":"overdue"` without a JSON parser.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReplacementStatus {
    pub state: ReplacementState,
    /// The running image's version (`<crate version>[/<runtime version>]`).
    pub version: String,
    /// What the launcher's `--version` reports: the activated version the
    /// replacement would run. `None` when it could not be read.
    pub activated_version: Option<String>,
    /// When the request was first made (seconds since the Unix epoch).
    pub requested_at_unix: u64,
    /// When this file was written (seconds since the Unix epoch).
    pub updated_at_unix: u64,
    /// How long live work had held the request when this file was written.
    pub waited_secs: u64,
    /// `--replacement-deadline`, in seconds.
    pub deadline_secs: u64,
    /// The live work holding the request, by kind and count.
    pub live_work: Vec<LiveWork>,
    /// [`LiveWork::describe`] of `live_work`, for readers without a JSON
    /// parser.
    pub live_work_text: String,
    /// Why the last replacement failed (`failed` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl ReplacementStatus {
    // The binary compiles this module too (main.rs declares it) and calls
    // only part of it; `ah health` and the tests use the rest.
    #[allow(dead_code)]
    /// Read the status file. `Ok(None)` when there is none: no replacement is
    /// pending, overdue or failed.
    pub fn read(path: &Path) -> std::io::Result<Option<Self>> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map(Some).map_err(|error| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("{}: {error}", path.display()),
                )
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// The status file of the daemon whose socket is `socket_path`: in the same
/// directory, so it has the socket directory's owner and group.
pub fn status_file_for(socket_path: &Path) -> PathBuf {
    socket_path.parent().unwrap_or_else(|| Path::new(".")).join(STATUS_FILE_NAME)
}

/// The running image's version, as the status file and the re-exec
/// environment name it: the crate version, then `/` and `AH_RUNTIME_VERSION`
/// when the launcher set one.
pub fn running_version() -> String {
    let version = env!("CARGO_PKG_VERSION");
    match std::env::var("AH_RUNTIME_VERSION") {
        Ok(runtime) if !runtime.is_empty() => format!("{version}/{runtime}"),
        _ => version.to_string(),
    }
}

fn unix_secs(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// Write `status` to `path`, replacing any earlier file atomically.
///
/// The file is written beside `path` under a fresh name (created exclusively,
/// so a planted file or link is never opened), given [`STATUS_FILE_MODE`]
/// and the owner and group of its directory (root and `agent-harbor` under
/// the services, as the socket gets them), and renamed over `path`, so a
/// reader never sees a partial file and `rename` replaces a link at `path`
/// rather than following it.
pub fn write_status(path: &Path, status: &ReplacementStatus) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    let mut text = serde_json::to_vec(status).map_err(std::io::Error::other)?;
    text.push(b'\n');
    let temporary = directory.join(format!(
        ".{STATUS_FILE_NAME}.{}.{}",
        std::process::id(),
        unix_secs(SystemTime::now())
    ));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(STATUS_FILE_MODE)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temporary)?;
        // The creation mode is masked by the umask; set it exactly.
        file.set_permissions(std::fs::Permissions::from_mode(STATUS_FILE_MODE))?;
        let owner = std::fs::metadata(directory)?;
        let (uid, gid) = (owner.uid(), owner.gid());
        let current = file.metadata()?;
        if current.uid() != uid || current.gid() != gid {
            std::os::unix::fs::fchown(&file, Some(uid), Some(gid))?;
        }
        file.write_all(&text)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Remove the status file; a missing file is not an error.
pub fn remove_status(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Reports a request that live work holds: `replacement_deferred` once, the
/// `pending` state at once, and, once the hold outlasts the deadline,
/// `replacement_overdue` at error level and the `overdue` state, repeated
/// every [`OVERDUE_REPEAT`] while it stays overdue
/// (specs/Daemon-Hot-Upgrades.md, "Under OpenRC: idle re-exec", "Deadline").
///
/// It never forces the replacement and never clears the request: the server
/// loop still replaces at the first moment without live work.
#[derive(Debug)]
pub struct ReplacementReporter {
    deadline: Duration,
    overdue_repeat: Duration,
    /// Where the state is kept; `None` keeps it nowhere (the log only).
    status_path: Option<PathBuf>,
    /// The launcher whose `--version` names the activated version.
    launcher: Option<PathBuf>,
    /// Per request: whether `replacement_deferred` was logged.
    deferred_logged: bool,
    /// Per request: when `replacement_overdue` was last logged.
    last_overdue: Option<std::time::Instant>,
    /// Per request: the activated version read at the last report.
    activated_version: Option<String>,
    /// How many times `replacement_overdue` was logged (for tests and the
    /// log's `report` field).
    overdue_reports: u64,
}

impl Default for ReplacementReporter {
    fn default() -> Self {
        Self::new(DEFAULT_REPLACEMENT_DEADLINE, None, None)
    }
}

impl ReplacementReporter {
    pub fn new(
        deadline: Duration,
        status_path: Option<PathBuf>,
        launcher: Option<PathBuf>,
    ) -> Self {
        Self {
            deadline,
            overdue_repeat: OVERDUE_REPEAT,
            status_path,
            launcher,
            deferred_logged: false,
            last_overdue: None,
            activated_version: None,
            overdue_reports: 0,
        }
    }

    // The binary compiles this module too (main.rs declares it) and calls
    // only part of it; `ah health` and the tests use the rest.
    #[allow(dead_code)]
    /// Repeat `replacement_overdue` every `period` instead of every 24
    /// hours (tests).
    pub fn with_overdue_repeat(mut self, period: Duration) -> Self {
        self.overdue_repeat = period;
        self
    }

    // The binary compiles this module too (main.rs declares it) and calls
    // only part of it; `ah health` and the tests use the rest.
    #[allow(dead_code)]
    /// How many times `replacement_overdue` has been logged.
    pub fn overdue_reports(&self) -> u64 {
        self.overdue_reports
    }

    /// No request is pending: forget the per-request reporting, so the next
    /// request is reported afresh. The status file is left as it is (a
    /// `failed` state stays until the next request or replacement).
    pub fn reset(&mut self) {
        self.deferred_logged = false;
        self.last_overdue = None;
        self.activated_version = None;
    }

    /// Live work (`live_work`, by kind and count) holds `request`. Called
    /// when the request arrives and on every re-check while it is held.
    pub async fn held(&mut self, request: &ReplacementRequest, live_work: &[LiveWork]) {
        let waited = request.waited();
        let described = LiveWork::describe(live_work);
        if !self.deferred_logged {
            self.deferred_logged = true;
            self.activated_version = self.read_activated_version().await;
            tracing::warn!(
                operation = "replacement_deferred",
                version = %running_version(),
                activated_version = self.activated_version.as_deref().unwrap_or("unknown"),
                live_work = %described,
                replacement_deadline_secs = self.deadline.as_secs(),
                "Replacement requested; waiting until the daemon has no live work"
            );
            if waited < self.deadline {
                self.keep(ReplacementState::Pending, request, live_work, None);
            }
        }
        if waited < self.deadline {
            return;
        }
        let due = self.last_overdue.is_none_or(|last| last.elapsed() >= self.overdue_repeat);
        if !due {
            return;
        }
        self.last_overdue = Some(std::time::Instant::now());
        self.overdue_reports += 1;
        // A newer package may have been activated since the request.
        self.activated_version = self.read_activated_version().await;
        tracing::error!(
            operation = "replacement_overdue",
            version = %running_version(),
            activated_version = self.activated_version.as_deref().unwrap_or("unknown"),
            waited_secs = waited.as_secs(),
            replacement_deadline_secs = self.deadline.as_secs(),
            live_work = %described,
            report = self.overdue_reports,
            "Replacement overdue: live work has held it past the deadline; the old binary keeps serving, and the daemon still replaces itself at its first moment without live work (rc-service ah-fs-snapshots-daemon restart forces it, stopping that work)"
        );
        self.keep(ReplacementState::Overdue, request, live_work, None);
    }

    /// The replacement failed with `reason`: keep the `failed` state.
    pub fn failed(&mut self, request: &ReplacementRequest, reason: &str) {
        self.keep(
            ReplacementState::Failed,
            request,
            &[],
            Some(reason.to_string()),
        );
    }

    fn keep(
        &self,
        state: ReplacementState,
        request: &ReplacementRequest,
        live_work: &[LiveWork],
        reason: Option<String>,
    ) {
        let Some(path) = &self.status_path else {
            return;
        };
        let now = SystemTime::now();
        let status = ReplacementStatus {
            state,
            version: running_version(),
            activated_version: self.activated_version.clone(),
            requested_at_unix: unix_secs(request.requested_at().unwrap_or(now)),
            updated_at_unix: unix_secs(now),
            waited_secs: request.waited().as_secs(),
            deadline_secs: self.deadline.as_secs(),
            live_work: live_work.to_vec(),
            live_work_text: LiveWork::describe(live_work),
            reason,
        };
        if let Err(error) = write_status(path, &status) {
            tracing::warn!(
                operation = "replacement_status_write_failed",
                path = %path.display(),
                state = state.as_str(),
                error = %error,
                "Cannot write the replacement status file"
            );
        }
    }

    async fn read_activated_version(&self) -> Option<String> {
        let launcher = self.launcher.clone()?;
        tokio::task::spawn_blocking(move || launcher_version(&launcher, PROBE_TIMEOUT).ok())
            .await
            .ok()
            .flatten()
    }
}

/// The first line `launcher --version` prints, bounded by `limit`: the
/// activated version the launcher would run.
pub fn launcher_version(launcher: &Path, limit: Duration) -> Result<String, String> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::Instant;

    let mut child = crate::supervisor_process::daemon_std_command(launcher)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot run {} --version: {error}", launcher.display()))?;
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(status)) => {
                return Err(format!(
                    "{} --version exited with {status}",
                    launcher.display()
                ));
            }
            Ok(None) if Instant::now() >= deadline => {
                // The probe is this function's own child; kill only it.
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{} --version did not finish within {limit:?}",
                    launcher.display()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                return Err(format!(
                    "cannot wait for {} --version: {error}",
                    launcher.display()
                ));
            }
        }
    }
    // `--version` prints one short line, far below a pipe's capacity, so
    // reading after the exit cannot deadlock on a full pipe.
    let mut output = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut output);
    }
    output
        .lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("{} --version printed nothing", launcher.display()))
}

/// Check that `path` may be executed as the daemon's replacement.
///
/// The daemon runs as root and executes this file with the root's
/// privileges, so it must be a file only root (or the daemon's own user,
/// which could replace the daemon anyway) can change: an absolute path to a
/// regular file owned by uid 0 or by `daemon_uid`, and writable by neither
/// its group nor others. These are the trust rules the daemon applies to its
/// socket directory. `daemon_uid` is the daemon's effective uid; under the
/// OpenRC service that is 0, so only a root-owned launcher is accepted there.
pub fn validate_replace_via(path: &Path, daemon_uid: u32) -> Result<PathBuf, String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    if !path.is_absolute() {
        return Err(format!("{} is not an absolute path", path.display()));
    }
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("cannot stat {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let owner = metadata.uid();
    if owner != 0 && owner != daemon_uid {
        return Err(format!(
            "{} is owned by uid {owner}, not by root or the daemon's uid {daemon_uid}",
            path.display()
        ));
    }
    let mode = metadata.permissions().mode();
    if mode & 0o022 != 0 {
        return Err(format!(
            "{} is writable by its group or others (mode {:o})",
            path.display(),
            mode & 0o7777
        ));
    }
    Ok(path.to_path_buf())
}

/// The next image's intake of the listener its predecessor left open.
///
/// Returns `Ok(None)` when neither variable is set (an ordinary start).
/// Returns `Ok(Some(fd))` only when every check holds: the variables parse,
/// `pid_var` is `own_pid`, and the descriptor is a listening `AF_UNIX`
/// stream socket bound to `socket_path`. The adopted descriptor is marked
/// close-on-exec, so no child the daemon spawns inherits the listener.
///
/// Otherwise returns `Err(reason)`. A refused descriptor that the variables
/// did name, and that belongs to this process (the PID matched), is closed
/// here, so the caller binds the socket itself with no stray listener left
/// open. A descriptor named with someone else's PID is left alone: it is not
/// this process's to close.
#[cfg(target_os = "linux")]
pub fn adopt_inherited_listener(
    fd_var: Option<&OsStr>,
    pid_var: Option<&OsStr>,
    own_pid: u32,
    socket_path: &Path,
) -> Result<Option<OwnedFd>, String> {
    let (fd_text, pid_text) = match (fd_var, pid_var) {
        (None, None) => return Ok(None),
        (Some(fd), Some(pid)) => (fd, pid),
        _ => {
            return Err(format!(
                "only one of {LISTEN_FD_ENV} and {LISTEN_PID_ENV} is set"
            ));
        }
    };
    let pid: u32 = pid_text
        .to_str()
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| format!("{LISTEN_PID_ENV}={pid_text:?} is not a process ID"))?;
    if pid != own_pid {
        return Err(format!(
            "{LISTEN_PID_ENV}={pid} is not this process ({own_pid}); the variables were inherited"
        ));
    }
    let fd: RawFd = fd_text
        .to_str()
        .and_then(|text| text.parse().ok())
        .filter(|fd: &RawFd| *fd > 2)
        .ok_or_else(|| format!("{LISTEN_FD_ENV}={fd_text:?} is not a descriptor above 2"))?;

    // SAFETY: fcntl(F_GETFD) only reads the descriptor table entry.
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
        return Err(format!("{LISTEN_FD_ENV}={fd} is not an open descriptor"));
    }
    // SAFETY: the PID check above makes this descriptor this process's own,
    // named to it by its previous image, and nothing else in the process
    // owns it: it was not opened by this image. Wrapping it transfers that
    // ownership, so every refusal below closes it.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    check_listening_unix_stream(fd, socket_path)?;
    set_cloexec(fd, true)
        .map_err(|error| format!("cannot mark the adopted listener close-on-exec: {error}"))?;
    Ok(Some(owned))
}

#[cfg(target_os = "linux")]
fn check_listening_unix_stream(fd: RawFd, socket_path: &Path) -> Result<(), String> {
    // SAFETY: fstat writes into a zeroed stat buffer we own.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        return Err(format!(
            "fstat of descriptor {fd} failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    if stat.st_mode & libc::S_IFMT != libc::S_IFSOCK {
        return Err(format!("descriptor {fd} is not a socket"));
    }
    let option = |name: libc::c_int, label: &str| -> Result<libc::c_int, String> {
        let mut value: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: value and len point to stack storage of the declared size.
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                name,
                (&mut value as *mut libc::c_int).cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(format!(
                "getsockopt({label}) on descriptor {fd} failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(value)
    };
    if option(libc::SO_DOMAIN, "SO_DOMAIN")? != libc::AF_UNIX {
        return Err(format!("descriptor {fd} is not an AF_UNIX socket"));
    }
    if option(libc::SO_TYPE, "SO_TYPE")? != libc::SOCK_STREAM {
        return Err(format!("descriptor {fd} is not a stream socket"));
    }
    if option(libc::SO_ACCEPTCONN, "SO_ACCEPTCONN")? == 0 {
        return Err(format!("descriptor {fd} is not listening"));
    }

    // SAFETY: getsockname writes at most `len` bytes into the zeroed address.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
    if unsafe {
        libc::getsockname(
            fd,
            (&mut address as *mut libc::sockaddr_un).cast(),
            &mut len,
        )
    } != 0
    {
        return Err(format!(
            "getsockname on descriptor {fd} failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let path_offset = std::mem::size_of::<libc::sa_family_t>();
    let path_len = (len as usize).saturating_sub(path_offset).min(address.sun_path.len());
    let raw: Vec<u8> = address.sun_path[..path_len]
        .iter()
        .map(|byte| *byte as u8)
        .take_while(|byte| *byte != 0)
        .collect();
    if raw.as_slice() != socket_path.as_os_str().as_bytes() {
        return Err(format!(
            "descriptor {fd} is bound to {:?}, not {}",
            String::from_utf8_lossy(&raw),
            socket_path.display()
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn adopt_inherited_listener(
    fd_var: Option<&OsStr>,
    pid_var: Option<&OsStr>,
    _own_pid: u32,
    _socket_path: &Path,
) -> Result<Option<OwnedFd>, String> {
    match (fd_var, pid_var) {
        (None, None) => Ok(None),
        _ => Err("idle re-exec is only supported on Linux".to_string()),
    }
}

/// Set or clear `FD_CLOEXEC` on `fd`.
pub fn set_cloexec(fd: RawFd, cloexec: bool) -> std::io::Result<()> {
    // SAFETY: F_GETFD/F_SETFD only read and write the descriptor's flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let wanted = if cloexec {
        flags | libc::FD_CLOEXEC
    } else {
        flags & !libc::FD_CLOEXEC
    };
    if unsafe { libc::fcntl(fd, libc::F_SETFD, wanted) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn set_blocking(fd: RawFd, blocking: bool) -> std::io::Result<()> {
    // SAFETY: F_GETFL/F_SETFL only read and write the descriptor's status flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let wanted = if blocking {
        flags & !libc::O_NONBLOCK
    } else {
        flags | libc::O_NONBLOCK
    };
    if unsafe { libc::fcntl(fd, libc::F_SETFL, wanted) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Make the listener the only descriptor above 2 that survives `execve`.
///
/// Rust and tokio open descriptors close-on-exec, but a PTY from
/// `openpty`, a `pipe()` or a descriptor received over `SCM_RIGHTS` without
/// `MSG_CMSG_CLOEXEC` may not be, and a descriptor the new image does not
/// know about would leak into it for good. So every descriptor from 3 up is
/// marked close-on-exec (`close_range(2)` with `CLOSE_RANGE_CLOEXEC`, Linux
/// 5.11, with a walk of `/proc/self/fd` when the kernel lacks it), and then
/// close-on-exec is cleared on the listener, which is also made blocking:
/// the next image sets the mode it wants.
///
/// See <https://man7.org/linux/man-pages/man2/close_range.2.html>.
pub fn prepare_descriptors(listener: RawFd) -> std::io::Result<()> {
    if !mark_all_cloexec_with_close_range() {
        mark_all_cloexec_by_walking()?;
    }
    set_cloexec(listener, false)?;
    set_blocking(listener, true)
}

/// Undo [`prepare_descriptors`] for the listener after a failed exec, so a
/// child spawned while the old image keeps serving does not inherit it, and
/// tokio can poll it again.
pub fn restore_listener(listener: RawFd) -> std::io::Result<()> {
    set_cloexec(listener, true)?;
    set_blocking(listener, false)
}

#[cfg(target_os = "linux")]
fn mark_all_cloexec_with_close_range() -> bool {
    // CLOSE_RANGE_CLOEXEC from <linux/close_range.h>.
    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
    // SAFETY: close_range with CLOSE_RANGE_CLOEXEC changes only descriptor
    // flags; it closes nothing.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3 as libc::c_uint,
            libc::c_uint::MAX,
            CLOSE_RANGE_CLOEXEC,
        )
    };
    rc == 0
}

#[cfg(not(target_os = "linux"))]
fn mark_all_cloexec_with_close_range() -> bool {
    false
}

/// The fallback of [`prepare_descriptors`]: mark each descriptor listed in
/// `/proc/self/fd` (or `/dev/fd`) close-on-exec.
pub fn mark_all_cloexec_by_walking() -> std::io::Result<()> {
    let listing = if Path::new("/proc/self/fd").is_dir() {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    // Collect first: the directory handle is itself a descriptor in the list.
    let fds: Vec<RawFd> = std::fs::read_dir(listing)?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().to_str().and_then(|name| name.parse().ok()))
        .filter(|fd: &RawFd| *fd > 2)
        .collect();
    for fd in fds {
        match set_cloexec(fd, true) {
            Ok(()) => {}
            // The directory handle closed after the listing; nothing to do.
            Err(error) if error.raw_os_error() == Some(libc::EBADF) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// The next image's environment: the current one, without stale values of
/// the three re-exec variables, plus their new values.
pub fn reexec_environment(
    current: impl IntoIterator<Item = (OsString, OsString)>,
    listener: RawFd,
    pid: u32,
    replaced_version: &str,
) -> Vec<(OsString, OsString)> {
    let ours = [LISTEN_FD_ENV, LISTEN_PID_ENV, REPLACED_VERSION_ENV];
    let mut environment: Vec<(OsString, OsString)> = current
        .into_iter()
        .filter(|(name, _)| !ours.iter().any(|ours| name.as_os_str() == OsStr::new(ours)))
        .collect();
    environment.push((LISTEN_FD_ENV.into(), listener.to_string().into()));
    environment.push((LISTEN_PID_ENV.into(), pid.to_string().into()));
    environment.push((REPLACED_VERSION_ENV.into(), replaced_version.into()));
    environment
}

/// Run `launcher --version`, bounded by `limit`. A launcher that cannot
/// start, exits non-zero or runs past the limit fails the replacement
/// before anything irreversible happens, and the old image keeps serving.
pub fn probe_launcher(launcher: &Path, limit: Duration) -> Result<(), String> {
    use std::process::Stdio;
    use std::time::Instant;

    let mut child = crate::supervisor_process::daemon_std_command(launcher)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot run {} --version: {error}", launcher.display()))?;
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(format!(
                    "{} --version exited with {status}",
                    launcher.display()
                ));
            }
            Ok(None) if Instant::now() >= deadline => {
                // The probe is this function's own child; kill only it.
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{} --version did not finish within {limit:?}",
                    launcher.display()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                return Err(format!(
                    "cannot wait for {} --version: {error}",
                    launcher.display()
                ));
            }
        }
    }
}

/// `execve` the launcher with `arguments` (argv\[1..\]) and `environment`.
///
/// On success it does not return; the process continues as the new image,
/// with the same PID. It returns only the reason the exec failed. `argv[0]`
/// is the launcher path. Exec from a multi-threaded process is defined:
/// every other thread ends with the old image.
pub fn exec_launcher(
    launcher: &Path,
    arguments: &[OsString],
    environment: &[(OsString, OsString)],
) -> String {
    use std::ffi::CString;

    let to_cstring = |bytes: &[u8]| CString::new(bytes.to_vec());
    let Ok(program) = to_cstring(launcher.as_os_str().as_bytes()) else {
        return "the launcher path contains a NUL byte".to_string();
    };
    let mut argv = vec![program.clone()];
    for argument in arguments {
        match to_cstring(argument.as_bytes()) {
            Ok(argument) => argv.push(argument),
            Err(_) => return "an argument contains a NUL byte".to_string(),
        }
    }
    let mut envp = Vec::with_capacity(environment.len());
    for (name, value) in environment {
        let mut entry = name.as_bytes().to_vec();
        entry.push(b'=');
        entry.extend_from_slice(value.as_bytes());
        match CString::new(entry) {
            Ok(entry) => envp.push(entry),
            Err(_) => return "an environment variable contains a NUL byte".to_string(),
        }
    }
    match nix::unistd::execve(&program, &argv, &envp) {
        Ok(never) => match never {},
        Err(errno) => format!("execve {} failed: {errno}", launcher.display()),
    }
}

/// Ignore SIGHUP for the exec window and return the previous disposition.
///
/// An ignored disposition survives `execve`, so a second upgrade request
/// that arrives while the next image starts cannot end the process; the next
/// image's own handler replaces it. [`restore_sighup`] puts back tokio's
/// handler when the exec fails.
pub fn ignore_sighup() -> std::io::Result<libc::sigaction> {
    // SAFETY: both sigaction structs are zero-initialised stack values; the
    // new one names SIG_IGN, which needs no handler code.
    unsafe {
        let mut ignore: libc::sigaction = std::mem::zeroed();
        ignore.sa_sigaction = libc::SIG_IGN;
        let mut previous: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(libc::SIGHUP, &ignore, &mut previous) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(previous)
    }
}

/// Restore the SIGHUP disposition [`ignore_sighup`] replaced.
pub fn restore_sighup(previous: &libc::sigaction) -> std::io::Result<()> {
    // SAFETY: `previous` was filled in by sigaction itself.
    if unsafe { libc::sigaction(libc::SIGHUP, previous, std::ptr::null_mut()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::fd::{AsRawFd, IntoRawFd};
    use std::os::unix::fs::PermissionsExt;

    fn own_uid() -> u32 {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() }
    }

    fn script(dir: &Path, name: &str, mode: u32) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        path
    }

    #[test]
    fn replace_via_path_must_be_trusted() {
        let temp = tempfile::tempdir().expect("tempdir");
        let good = script(temp.path(), "launcher", 0o755);
        assert_eq!(
            validate_replace_via(&good, own_uid()).as_deref(),
            Ok(good.as_path())
        );

        let relative = Path::new("launcher");
        assert!(
            validate_replace_via(relative, own_uid()).is_err(),
            "relative path"
        );
        assert!(
            validate_replace_via(&temp.path().join("missing"), own_uid()).is_err(),
            "missing path"
        );
        assert!(
            validate_replace_via(temp.path(), own_uid()).is_err(),
            "directory"
        );
        let group_writable = script(temp.path(), "group-writable", 0o775);
        assert!(
            validate_replace_via(&group_writable, own_uid()).is_err(),
            "mode 0775"
        );
        let world_writable = script(temp.path(), "world-writable", 0o757);
        assert!(
            validate_replace_via(&world_writable, own_uid()).is_err(),
            "mode 0757"
        );
        if own_uid() != 0 {
            // Owned by this (non-root) user, but the daemon is someone else.
            assert!(
                validate_replace_via(&good, own_uid() + 1).is_err(),
                "a file owned by neither root nor the daemon's uid"
            );
        }
    }

    fn listener_at(dir: &Path) -> (std::os::unix::net::UnixListener, PathBuf) {
        let path = dir.join("daemon.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");
        (listener, path)
    }

    fn vars(fd: RawFd, pid: u32) -> (OsString, OsString) {
        (fd.to_string().into(), pid.to_string().into())
    }

    #[test]
    fn intake_accepts_matching_listener_and_marks_it_cloexec() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (listener, path) = listener_at(temp.path());
        let fd = listener.into_raw_fd();
        set_cloexec(fd, false).expect("clear cloexec as the exec leaves it");
        let (fd_var, pid_var) = vars(fd, std::process::id());
        let adopted =
            adopt_inherited_listener(Some(&fd_var), Some(&pid_var), std::process::id(), &path)
                .expect("adopted")
                .expect("a descriptor");
        assert_eq!(adopted.as_raw_fd(), fd);
        // SAFETY: F_GETFD only reads the flags.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert!(
            flags & libc::FD_CLOEXEC != 0,
            "adopted listener is inheritable"
        );
    }

    #[test]
    fn intake_without_variables_is_an_ordinary_start() {
        let temp = tempfile::tempdir().expect("tempdir");
        assert!(matches!(
            adopt_inherited_listener(None, None, 1, &temp.path().join("x")),
            Ok(None)
        ));
    }

    #[test]
    fn intake_refuses_pid_mismatch() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (listener, path) = listener_at(temp.path());
        let (fd_var, pid_var) = vars(listener.as_raw_fd(), std::process::id() + 1);
        let result =
            adopt_inherited_listener(Some(&fd_var), Some(&pid_var), std::process::id(), &path);
        assert!(result.is_err(), "{result:?}");
        // Not this process's descriptor to close: it must still be open.
        // SAFETY: F_GETFD only reads the flags.
        assert!(unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_GETFD) } >= 0);
    }

    #[test]
    fn intake_refuses_wrong_path() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (listener, _path) = listener_at(temp.path());
        let fd = listener.into_raw_fd();
        let (fd_var, pid_var) = vars(fd, std::process::id());
        let result = adopt_inherited_listener(
            Some(&fd_var),
            Some(&pid_var),
            std::process::id(),
            &temp.path().join("other.sock"),
        );
        assert!(result.is_err(), "{result:?}");
        // The refused descriptor was this process's: it is closed.
        // SAFETY: F_GETFD only reads the flags.
        assert!(
            unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0,
            "refused fd left open"
        );
    }

    #[test]
    fn intake_refuses_non_socket() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = std::fs::File::create(temp.path().join("file")).expect("file");
        let fd = file.into_raw_fd();
        let (fd_var, pid_var) = vars(fd, std::process::id());
        let result = adopt_inherited_listener(
            Some(&fd_var),
            Some(&pid_var),
            std::process::id(),
            &temp.path().join("file"),
        );
        assert!(result.is_err(), "{result:?}");
    }

    #[test]
    fn intake_refuses_non_listening_socket() {
        let (left, _right) = std::os::unix::net::UnixStream::pair().expect("pair");
        let fd = left.into_raw_fd();
        let (fd_var, pid_var) = vars(fd, std::process::id());
        let result = adopt_inherited_listener(
            Some(&fd_var),
            Some(&pid_var),
            std::process::id(),
            Path::new("/nonexistent"),
        );
        assert!(result.is_err(), "{result:?}");
    }

    #[test]
    fn intake_refuses_datagram_socket() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("dgram.sock");
        let socket = std::os::unix::net::UnixDatagram::bind(&path).expect("bind");
        let fd = socket.into_raw_fd();
        let (fd_var, pid_var) = vars(fd, std::process::id());
        let result =
            adopt_inherited_listener(Some(&fd_var), Some(&pid_var), std::process::id(), &path);
        assert!(result.is_err(), "{result:?}");
    }

    #[test]
    fn intake_refuses_garbage_and_half_set_variables() {
        let path = Path::new("/nonexistent");
        let own = std::process::id();
        let pid: OsString = own.to_string().into();
        for fd in ["", "abc", "-1", "2"] {
            let fd: OsString = fd.into();
            assert!(
                adopt_inherited_listener(Some(&fd), Some(&pid), own, path).is_err(),
                "accepted fd {fd:?}"
            );
        }
        let fd: OsString = "7".into();
        assert!(adopt_inherited_listener(Some(&fd), None, own, path).is_err());
        assert!(adopt_inherited_listener(None, Some(&pid), own, path).is_err());
    }

    fn is_cloexec(fd: RawFd) -> bool {
        // SAFETY: F_GETFD only reads the flags.
        unsafe { libc::fcntl(fd, libc::F_GETFD) & libc::FD_CLOEXEC != 0 }
    }

    fn inheritable_pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [0; 2];
        // SAFETY: pipe writes two descriptors into the array; flags 0 leaves
        // them inheritable, which is the case under test.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: both descriptors were just created and are owned here.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn prepare_marks_every_other_fd_cloexec() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (listener, _path) = listener_at(temp.path());
        let (read, write) = inheritable_pipe();
        assert!(!is_cloexec(read.as_raw_fd()) && !is_cloexec(write.as_raw_fd()));

        prepare_descriptors(listener.as_raw_fd()).expect("prepare");
        assert!(
            is_cloexec(read.as_raw_fd()),
            "pipe read end stays inheritable"
        );
        assert!(
            is_cloexec(write.as_raw_fd()),
            "pipe write end stays inheritable"
        );
        assert!(
            !is_cloexec(listener.as_raw_fd()),
            "listener would close at exec"
        );

        restore_listener(listener.as_raw_fd()).expect("restore");
        assert!(
            is_cloexec(listener.as_raw_fd()),
            "restored listener is inheritable"
        );
    }

    #[test]
    fn walking_fallback_marks_every_other_fd_cloexec() {
        let (read, write) = inheritable_pipe();
        mark_all_cloexec_by_walking().expect("walk");
        assert!(is_cloexec(read.as_raw_fd()) && is_cloexec(write.as_raw_fd()));
    }

    #[test]
    fn reexec_env_replaces_stale_values() {
        let current = vec![
            (OsString::from("PATH"), OsString::from("/usr/bin")),
            (OsString::from(LISTEN_FD_ENV), OsString::from("99")),
            (OsString::from(LISTEN_PID_ENV), OsString::from("1")),
            (OsString::from(REPLACED_VERSION_ENV), OsString::from("old")),
        ];
        let environment = reexec_environment(current, 5, 42, "1.2.3");
        let get = |name: &str| {
            let matches: Vec<_> = environment
                .iter()
                .filter(|(key, _)| key == name)
                .map(|(_, v)| v.clone())
                .collect();
            assert_eq!(matches.len(), 1, "{name} appears {} times", matches.len());
            matches[0].clone()
        };
        assert_eq!(get("PATH"), "/usr/bin");
        assert_eq!(get(LISTEN_FD_ENV), "5");
        assert_eq!(get(LISTEN_PID_ENV), "42");
        assert_eq!(get(REPLACED_VERSION_ENV), "1.2.3");
    }

    #[test]
    fn probe_accepts_success_and_refuses_failure_and_hang() {
        let temp = tempfile::tempdir().expect("tempdir");
        let ok = script(temp.path(), "ok", 0o755);
        assert_eq!(probe_launcher(&ok, PROBE_TIMEOUT), Ok(()));
        let failing = temp.path().join("failing");
        std::fs::write(&failing, "#!/bin/sh\nexit 1\n").expect("write");
        std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        assert!(probe_launcher(&failing, PROBE_TIMEOUT).is_err());
        let hanging = temp.path().join("hanging");
        std::fs::write(&hanging, "#!/bin/sh\nexec sleep 30\n").expect("write");
        std::fs::set_permissions(&hanging, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let started = std::time::Instant::now();
        assert!(probe_launcher(&hanging, Duration::from_millis(300)).is_err());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the probe bound was not applied"
        );
    }

    fn status(state: ReplacementState) -> ReplacementStatus {
        ReplacementStatus {
            state,
            version: "1.0.0".to_string(),
            activated_version: Some("ah-fs-snapshots-daemon 1.1.0".to_string()),
            requested_at_unix: 10,
            updated_at_unix: 20,
            waited_secs: 10,
            deadline_secs: 86400,
            live_work: vec![LiveWork::new("client connection", 2)],
            live_work_text: "client connection (2)".to_string(),
            reason: None,
        }
    }

    #[test]
    fn status_file_round_trips_compact_with_mode_0640() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join(STATUS_FILE_NAME);
        assert_eq!(ReplacementStatus::read(&path).expect("read missing"), None);
        let written = status(ReplacementState::Overdue);
        write_status(&path, &written).expect("write");
        assert_eq!(
            ReplacementStatus::read(&path).expect("read").as_ref(),
            Some(&written)
        );
        let text = std::fs::read_to_string(&path).expect("text");
        // The shell readers match these byte sequences.
        assert!(text.contains("\"state\":\"overdue\""), "{text}");
        assert!(
            text.contains("\"live_work_text\":\"client connection (2)\""),
            "{text}"
        );
        assert!(!text.contains("reason"), "{text}");
        let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o7777;
        assert_eq!(mode, STATUS_FILE_MODE);
        // No temporary file is left beside it.
        let names: Vec<_> = std::fs::read_dir(temp.path())
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from(STATUS_FILE_NAME)]);

        remove_status(&path).expect("remove");
        remove_status(&path).expect("removing a missing file is not an error");
        assert_eq!(ReplacementStatus::read(&path).expect("read"), None);
    }

    #[test]
    fn status_write_replaces_a_link_instead_of_following_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let target = temp.path().join("victim");
        std::fs::write(&target, "untouched").expect("victim");
        let path = temp.path().join(STATUS_FILE_NAME);
        std::os::unix::fs::symlink(&target, &path).expect("plant link");
        write_status(&path, &status(ReplacementState::Pending)).expect("write");
        assert_eq!(
            std::fs::read_to_string(&target).expect("victim"),
            "untouched"
        );
        assert!(!std::fs::symlink_metadata(&path).expect("lstat").file_type().is_symlink());
    }

    #[test]
    fn unreadable_status_is_an_error_not_an_absent_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join(STATUS_FILE_NAME);
        std::fs::write(&path, "not json").expect("write");
        assert!(ReplacementStatus::read(&path).is_err());
    }

    fn version_script(dir: &Path) -> PathBuf {
        let path = dir.join("launcher");
        std::fs::write(
            &path,
            "#!/bin/sh\n[ \"$1\" = --version ] && echo 'ah-fs-snapshots-daemon 9.9.9' && echo second\n",
        )
        .expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    #[test]
    fn launcher_version_reads_the_first_line() {
        let temp = tempfile::tempdir().expect("tempdir");
        let launcher = version_script(temp.path());
        assert_eq!(
            launcher_version(&launcher, PROBE_TIMEOUT).as_deref(),
            Ok("ah-fs-snapshots-daemon 9.9.9")
        );
        let silent = script(temp.path(), "silent", 0o755);
        assert!(launcher_version(&silent, PROBE_TIMEOUT).is_err());
        assert!(launcher_version(&temp.path().join("missing"), PROBE_TIMEOUT).is_err());
    }

    fn state_of(path: &Path) -> Option<ReplacementStatus> {
        ReplacementStatus::read(path).expect("read status")
    }

    /// The Deadline rule at the reporter: pending at once, overdue only past
    /// the deadline, repeated only after the repeat period, failed with its
    /// reason. The request itself is never cleared.
    #[tokio::test]
    async fn reporter_keeps_pending_then_overdue_and_repeats_on_its_period() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join(STATUS_FILE_NAME);
        let launcher = version_script(temp.path());
        let mut reporter = ReplacementReporter::new(
            Duration::from_millis(300),
            Some(path.clone()),
            Some(launcher),
        )
        .with_overdue_repeat(Duration::from_millis(400));
        let request = ReplacementRequest::new();
        request.request();
        let work = [LiveWork::new("client connection", 1)];

        reporter.held(&request, &work).await;
        let pending = state_of(&path).expect("pending state");
        assert_eq!(pending.state, ReplacementState::Pending);
        assert_eq!(pending.deadline_secs, 0, "300 ms rounds down to 0 s");
        assert_eq!(
            pending.activated_version.as_deref(),
            Some("ah-fs-snapshots-daemon 9.9.9")
        );
        assert_eq!(pending.live_work, work);
        assert_eq!(reporter.overdue_reports(), 0);

        tokio::time::sleep(Duration::from_millis(350)).await;
        reporter.held(&request, &work).await;
        assert_eq!(
            state_of(&path).expect("state").state,
            ReplacementState::Overdue
        );
        assert_eq!(reporter.overdue_reports(), 1);
        reporter.held(&request, &work).await;
        assert_eq!(reporter.overdue_reports(), 1, "repeated before its period");
        tokio::time::sleep(Duration::from_millis(450)).await;
        reporter.held(&request, &work).await;
        assert_eq!(
            reporter.overdue_reports(),
            2,
            "not repeated after its period"
        );
        assert!(request.is_pending(), "the reporter cleared the request");

        reporter.failed(&request, "execve failed: ENOENT");
        let failed = state_of(&path).expect("failed state");
        assert_eq!(failed.state, ReplacementState::Failed);
        assert_eq!(failed.reason.as_deref(), Some("execve failed: ENOENT"));
        assert!(failed.live_work.is_empty());

        // A new request after a reset is reported afresh.
        request.clear();
        reporter.reset();
        request.request();
        reporter.held(&request, &work).await;
        assert_eq!(
            state_of(&path).expect("state").state,
            ReplacementState::Pending
        );
    }

    #[tokio::test]
    async fn reporter_without_a_status_path_writes_nothing() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut reporter = ReplacementReporter::new(Duration::ZERO, None, None);
        let request = ReplacementRequest::new();
        request.request();
        reporter.held(&request, &[LiveWork::new("x", 1)]).await;
        assert_eq!(reporter.overdue_reports(), 1);
        assert_eq!(std::fs::read_dir(temp.path()).expect("list").count(), 0);
    }

    #[test]
    fn status_file_sits_beside_the_socket() {
        assert_eq!(
            status_file_for(Path::new("/run/agentharborfsd/ah-fs-snapshots-daemon")),
            Path::new("/run/agentharborfsd/replacement-status.json")
        );
    }

    #[test]
    fn requests_coalesce_and_clear() {
        let request = ReplacementRequest::new();
        assert!(!request.is_pending());
        request.request();
        request.request();
        assert!(request.is_pending());
        request.clear();
        assert!(!request.is_pending());
    }
}
