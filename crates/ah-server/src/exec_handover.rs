// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The in-place hand-over of the daemon: drain, then `execve(2)` the new
//! build under the same pid.
//!
//! `specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)" (operator
//! decision, 2026-11-20). On macOS the daemon is launchd's job (DMI-AREQ1
//! decision D6, `crate::launchd_start`), and launchd runs one instance per
//! label, so an activation cannot start an overlapping successor as a second
//! instance of the job. Instead the running daemon drains its in-flight
//! requests and execs the new build in place: the process stays launchd's job
//! and keeps the identity its macOS grants are attributed to. Linux and other
//! platforms keep the overlapping hand-over (`ah_cli::daemon::upgrade`); this
//! module is the mechanism on any Unix, so its tests run everywhere.
//!
//! # Files beside the PID file
//!
//! All of them are private files of this user
//! ([`crate::private_request`]: `0600`, owned by the effective user, read with
//! `O_NOFOLLOW`):
//!
//! * `<pid file>.exec-request` ([`ExecRequest`]): the activation coordinator
//!   names the build to exec and signals the daemon ([`EXEC_REQUEST_SIGNAL`]).
//!   Fresh for [`REQUEST_FRESH_FOR`], consumed once.
//! * `<pid file>.exec-state` ([`ExecState`]): written by the image that execs,
//!   read by the image it execs. It carries the descriptor numbers of the
//!   listening sockets passed across the exec, which are the only descriptors
//!   whose close-on-exec flag is cleared. Fresh for [`STATE_FRESH_FOR`],
//!   consumed once, and only by the same pid. Nothing of the hand-over goes
//!   through the environment.
//! * `<pid file>.exec-record` ([`ExecRecord`]): the durable record of the
//!   hand-over: the previous build (a private copy of the running
//!   executable, with its file identity), the identity of the target checked
//!   before the drain, and the stage reached. It is how the coordinator
//!   learns the outcome and how a failed new build is replaced by the
//!   previous one ([`ExecStage`]).
//! * `<pid file>.exec-known-bad` ([`KnownBadBuild`]): written when a fallback
//!   happens. It names the failed build by its file identity (at the path the
//!   service manager starts, the app bundle's daemon binary) and the retained
//!   copy of the previous build in `<pid file>.exec-previous/` (an owner-only
//!   directory that is never followed through a link). Every later start of
//!   the registered program that finds itself to be the failed build execs the
//!   retained copy instead ([`startup`]); installing a different build at that
//!   path clears it.
//!
//! # Failure handling (no crash loop, no ping-pong)
//!
//! * The target must run (`--version`) before the daemon drains
//!   ([`preflight`]); a target that does not is refused and the daemon keeps
//!   serving. Its file identity (device, inode, size, mtime, mode, owner) is
//!   recorded then and checked again immediately before `execve`: a target
//!   that changed meanwhile is not exec'd. The drained daemon then restarts
//!   its own build in place with the listeners ([`ExecStage::Aborted`]), so it
//!   serves on, and the coordinator is told.
//! * `execve` failing after the drain: the image is intact, and it execs its
//!   own preserved copy (the previous build) with the listeners.
//! * The new image failing to start, or not ready within its budget: it execs
//!   the previous build with the listeners ([`fall_back_now`], the readiness
//!   watchdog of [`startup`]).
//! * The new image dying before it is ready (a crash): launchd's `KeepAlive`
//!   restarts the job's registered program, whose [`startup`] finds the record
//!   still at [`ExecStage::ExecPending`] and execs the previous build. The
//!   restarted process runs that check before anything else, so one restart
//!   is all launchd sees and its throttle is not tripped repeatedly.
//! * The record moves to [`ExecStage::FallenBack`] durably *before* a fallback
//!   exec, so a fallback happens at most once per hand-over, and the failed
//!   build is recorded as known bad ([`KnownBadBuild`]) at the same time.
//!   launchd restarts the registered program (the bundle path, which now holds
//!   the failed build) after any later crash of the previous build, or at
//!   login: that start finds itself to be the known-bad build and execs the
//!   retained previous build before doing anything else, once per start. The
//!   retained build never execs anything at startup, so nothing ping-pongs; a
//!   retained build that crashes is restarted by launchd the same way, one
//!   exec per start, as any crashing build is.

use std::ffi::{CString, OsString};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::private_request::{
    now_ms, read_own_private_file, sibling_path, take_fresh_request, write_private_file,
};

/// The signal with which the coordinator tells the daemon an
/// [`ExecRequest`] is waiting. `SIGWINCH`'s default disposition is to ignore
/// it (<https://man7.org/linux/man-pages/man7/signal.7.html>), so a daemon of
/// an older build, which installs no handler, is not killed by it: the
/// coordinator then sees the request untaken and says so.
pub const EXEC_REQUEST_SIGNAL: libc::c_int = libc::SIGWINCH;

/// How long an [`ExecRequest`] is honoured after it was written.
pub const REQUEST_FRESH_FOR: Duration = crate::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT;

/// How long an [`ExecState`] is honoured: it is read by the image the exec
/// starts, moments after it was written.
pub const STATE_FRESH_FOR: Duration = Duration::from_secs(60);

/// Seconds a new image has to become ready before it is replaced by the
/// previous build (default [`DEFAULT_READY_TIMEOUT`]).
pub const READY_TIMEOUT_ENV: &str = "AH_DAEMON_EXEC_READY_TIMEOUT_SECS";

/// Default of [`READY_TIMEOUT_ENV`]: the client discovery budget.
pub const DEFAULT_READY_TIMEOUT: Duration = crate::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT;

/// Test hook: a fault the image started by an in-place exec (not a fallback,
/// not a fresh start) shows before it is ready. `fail-startup` (its start
/// returns an error), `hang-before-ready`, `abort-before-ready` (it dies), or
/// `file:<path>`: the fault written in that file, none while it is missing
/// (so a test can make one build fail and a later one succeed).
/// Read by [`test_fault_before_ready`]; inert unless set.
pub const TEST_FAULT_ENV: &str = "AH_TEST_EXEC_HANDOVER_FAULT";

/// Test hook: while this file exists, the image about to exec the new build
/// waits (at most a minute) after it preserved itself and wrote the record,
/// right before it checks the target's identity again and execs it, so a test
/// can replace the target meanwhile (a target that changed between its check
/// and the exec). On entering the hold it writes [`test_hold_entered_path`].
pub const TEST_HOLD_FILE_ENV: &str = "AH_TEST_EXEC_HANDOVER_HOLD_FILE";

/// Test hook: the directories (`:`-separated) an installed app bundle is
/// looked for in by the bundle redirect of [`startup`], instead of the
/// host's (`/Applications`, `~/Applications`). Setting it also enables the
/// redirect where it is otherwise off (off macOS, under the test harness).
pub const TEST_APP_BUNDLE_DIRS_ENV: &str = "AH_TEST_EXEC_HANDOVER_APP_BUNDLE_DIRS";

/// Test hook: when set (to anything), the exec of the new build fails as an
/// `execve(2)` that returns would (`ENOEXEC`), after the identity check. The
/// path of the fallback that follows is the production one.
pub const TEST_EXECVE_FAILS_ENV: &str = "AH_TEST_EXEC_HANDOVER_EXECVE_FAILS";

/// Test hook: milliseconds the new build waits before it removes its preserved
/// previous build on becoming ready ([`mark_ready`]), so a test can tell
/// whether `serving` is recorded before or after the removal. Capped at
/// [`TEST_SLOW_CLEANUP_MAX`], so a stray value only delays the record.
pub const TEST_SLOW_CLEANUP_ENV: &str = "AH_TEST_EXEC_HANDOVER_SLOW_CLEANUP_MS";

/// The longest wait [`TEST_SLOW_CLEANUP_ENV`] can ask for.
const TEST_SLOW_CLEANUP_MAX: Duration = Duration::from_secs(10);

fn test_slow_cleanup() {
    if let Some(ms) = std::env::var(TEST_SLOW_CLEANUP_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
    {
        std::thread::sleep(Duration::from_millis(ms).min(TEST_SLOW_CLEANUP_MAX));
    }
}

/// Test hook: when set (to anything), the image started as the new build owes
/// one more database migration than its build has, as a build that adds one
/// does (`ah_local_db::connection::deferred_migrations::enable_test_extra_migration`).
pub const TEST_EXTRA_MIGRATION_ENV: &str = "AH_TEST_EXEC_HANDOVER_EXTRA_MIGRATION";

/// Test hook: the path of a file. While it exists, every database open of
/// this daemon (any image) holds back the migrations it finds pending, as the
/// image started as the new build does until its commit; that image's commit
/// still applies them. A test stands in this way for a previous build that
/// does not know a newer build's migrations: it creates the file, gives the
/// database an older schema, and hands the daemon over in place
/// (`ah_local_db::connection::deferred_migrations::hold_while_file_exists`).
pub const TEST_HOLD_MIGRATIONS_ENV: &str = "AH_TEST_EXEC_HANDOVER_HOLD_MIGRATIONS";

/// Write a line to standard error, where the service manager keeps the
/// daemon's output: used where logging does not run (before it is set up, or
/// in the moments before an exec, whose buffered log lines may be lost).
fn report(message: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr().lock(), "ah daemon: {message}");
}

/// A listening socket's key: its role and, for a Unix-domain socket, the path
/// it is bound to (`getsockname(2)`). Two sockets of one role are told apart
/// by their paths: an `AH_HOME` daemon serves two task-manager sockets
/// (`specs/Auto-Daemonization.md` AD-AREQ10), and both cross an exec.
pub type ListenerKey = (ListenerRole, Option<PathBuf>);

/// Listening sockets by key, with a descriptor each.
type RoleDescriptors = Vec<(ListenerKey, RawFd)>;

/// How long a failed new image lets the requests it accepted finish before it
/// execs the previous build ([`fall_back_now`]).
const FALLBACK_SETTLE: Duration = Duration::from_millis(500);

/// Environment the exec does not carry into the new image: the payload stamp
/// its spawner gave the old image (the new build computes its own) and the
/// readiness token of its spawner, whose channel is gone.
const ENV_NOT_CARRIED: &[&str] = &["AH_DAEMON_PAYLOAD_VERSION", crate::client::READY_TOKEN_ENV];

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// `<pid file>.exec-request`.
pub fn exec_request_path(pid_file: &Path) -> PathBuf {
    sibling_path(pid_file, ".exec-request")
}

/// `<pid file>.exec-state`.
pub fn exec_state_path(pid_file: &Path) -> PathBuf {
    sibling_path(pid_file, ".exec-state")
}

/// `<pid file>.exec-record`.
pub fn exec_record_path(pid_file: &Path) -> PathBuf {
    sibling_path(pid_file, ".exec-record")
}

/// `<pid file>.exec-previous`: the owner-only directory holding the preserved
/// copy of the previous build: while a hand-over is undecided, and after a
/// fallback for as long as the previous build serves in place of the failed
/// one ([`KnownBadBuild`]).
pub fn previous_build_dir(pid_file: &Path) -> PathBuf {
    sibling_path(pid_file, ".exec-previous")
}

/// `<pid file>.exec-known-bad` ([`KnownBadBuild`]).
pub fn known_bad_path(pid_file: &Path) -> PathBuf {
    sibling_path(pid_file, ".exec-known-bad")
}

/// The coordinator's request: exec `target` in place of the daemon `daemon_pid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecRequest {
    /// Names this hand-over in the [`ExecRecord`] the daemon writes.
    pub request_id: String,
    /// When the request was written (Unix milliseconds).
    pub requested_at_ms: i64,
    /// The daemon the request is for; another process ignores it.
    pub daemon_pid: u32,
    /// The executable to exec.
    pub target: PathBuf,
    /// What the activation publishes about the build it hands over to, which
    /// the new image runs with in place of the old image's values (absent:
    /// the old image's are kept).
    #[serde(default, flatten)]
    pub runtime: ExecRuntime,
}

/// The values naming the build the new image runs, published by the
/// activation and carried in the private request file (never through the
/// environment of the coordinator): `AH_RUNTIME_ROOT`, the installed-version
/// directory, and `AH_ACTIVATION_STORE`, the store that governs it. The new
/// image runs with the old image's environment otherwise, `PATH` included
/// (`specs/Live-Upgrades.md` OD-18: a hand-over never changes the host-tool
/// fingerprint by itself); a fallback or restart image runs with the old
/// image's environment as it was.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecRuntime {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_store: Option<PathBuf>,
}

impl ExecRuntime {
    /// The environment entries these values replace in the new image.
    fn environment(&self) -> Vec<(OsString, OsString)> {
        [
            (crate::current_build::RUNTIME_ROOT_ENV, &self.runtime_root),
            ("AH_ACTIVATION_STORE", &self.activation_store),
        ]
        .into_iter()
        .filter_map(|(key, value)| {
            value
                .as_ref()
                .map(|value| (OsString::from(key), value.as_os_str().to_os_string()))
        })
        .collect()
    }
}

/// The role of a listening socket passed across the exec. The new image takes
/// each by role, so it uses a passed socket only where the old image did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ListenerRole {
    /// The control socket (`--control-sock`).
    Control,
    /// The ACP socket (`--acp-uds`).
    Acp,
    /// The task-manager socket (`--task-manager-sock`).
    TaskManager,
    /// The REST listener.
    Rest,
    /// The REST server's session listener (loopback, ephemeral port).
    Session,
}

/// A listening socket passed across the exec, by descriptor number.
///
/// The image started takes each by role and, for a Unix-domain socket, by the
/// path it is bound to, which it reads from the descriptor itself
/// (`getsockname(2)`) before it adopts one: `path` names it for the record,
/// and an image that predates the field ignores it. The `ExecState` an image
/// writes lists the sockets in the order they were registered, so an image
/// that predates `path` and takes the first socket of a role takes the one it
/// knows (AD-AREQ10: the daemon registers the transition path before `run/`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassedListener {
    pub role: ListenerRole,
    pub fd: RawFd,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
}

/// What the image that execs hands the image it starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecState {
    pub requested_at_ms: i64,
    /// The pid of the exec (the same before and after it).
    pub pid: u32,
    pub request_id: String,
    /// The image started is the previous build, after a failed hand-over.
    pub fallback: bool,
    /// The image started is this same build again, after a hand-over that
    /// did not exec its target (it changed after its check).
    #[serde(default)]
    pub restart: bool,
    /// The program the service manager starts, which the image started (a
    /// preserved copy) stands in for: the hand-over's target. `None` when
    /// the image started is that program itself.
    #[serde(default)]
    pub program: Option<PathBuf>,
    pub listeners: Vec<PassedListener>,
}

/// A build on disk, identified by its file: what a fallback execs, and only
/// while the file is still the one recorded. Also the identity of a target,
/// taken when it is checked and compared again right before it is exec'd.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildRecord {
    pub path: PathBuf,
    pub len: u64,
    pub dev: u64,
    pub ino: u64,
    #[serde(default)]
    pub mtime: i64,
    #[serde(default)]
    pub mtime_nsec: i64,
    #[serde(default)]
    pub mode: u32,
    #[serde(default)]
    pub uid: u32,
}

impl BuildRecord {
    fn from_metadata(path: &Path, metadata: &std::fs::Metadata) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt as _;
        if !metadata.is_file() {
            return Err(io::Error::other(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        Ok(Self {
            path: path.to_path_buf(),
            len: metadata.len(),
            dev: metadata.dev(),
            ino: metadata.ino(),
            mtime: metadata.mtime(),
            mtime_nsec: metadata.mtime_nsec(),
            mode: metadata.mode(),
            uid: metadata.uid(),
        })
    }

    /// The file at `path` itself (a link is not followed).
    fn of(path: &Path) -> io::Result<Self> {
        Self::from_metadata(path, &std::fs::symlink_metadata(path)?)
    }

    /// The file `execve(path)` would run (a link is followed, as `execve`
    /// follows it).
    pub fn of_target(path: &Path) -> io::Result<Self> {
        Self::from_metadata(path, &std::fs::metadata(path)?)
    }

    /// The file `file` (open) refers to, named `path`.
    fn of_open(path: &Path, file: &std::fs::File) -> io::Result<Self> {
        Self::from_metadata(path, &file.metadata()?)
    }

    /// Whether `other` is the same file with the same contents as far as its
    /// metadata tells: device, inode, size and modification time. (Mode and
    /// owner do not change what runs; [`PartialEq`] compares them too.)
    pub fn same_build(&self, other: &Self) -> bool {
        (self.dev, self.ino, self.len, self.mtime, self.mtime_nsec)
            == (
                other.dev,
                other.ino,
                other.len,
                other.mtime,
                other.mtime_nsec,
            )
    }

    /// Whether the file at the recorded path is still the recorded one.
    fn still_on_disk(&self) -> io::Result<()> {
        let now = Self::of(&self.path)?;
        if now == *self {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "the preserved previous build {} changed since it was recorded",
                self.path.display()
            )))
        }
    }
}

/// A build that failed to become ready after an in-place hand-over, and the
/// retained previous build that serves in its place
/// (`<pid file>.exec-known-bad`).
///
/// launchd restarts the program its registration names, the app bundle's
/// daemon binary, which after an in-place update is the failed build. Every
/// image's [`startup`] therefore checks this record first: an image that is
/// the known-bad build execs [`Self::good`] instead (bounded: once per start,
/// and the retained build never execs anything at startup). The record holds
/// until the file at [`Self::bad`]'s path is another build (an update was
/// installed), or until a later hand-over to a different build serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownBadBuild {
    /// The failed build, at the path the service manager starts.
    pub bad: BuildRecord,
    /// The retained previous build, inside [`previous_build_dir`].
    pub good: BuildRecord,
    /// Why the failed build was replaced.
    pub reason: String,
    /// The hand-over that failed.
    pub request_id: String,
    pub recorded_at_ms: i64,
}

/// The known-bad record of the daemon of `pid_file`, when it is this user's
/// private file and decodes.
pub fn read_known_bad(pid_file: &Path) -> Option<KnownBadBuild> {
    let body = read_own_private_file(&known_bad_path(pid_file)).ok()?.ok()?;
    serde_json::from_slice(&body).ok()
}

pub(crate) fn write_known_bad(pid_file: &Path, known_bad: &KnownBadBuild) -> io::Result<()> {
    let body = serde_json::to_vec(known_bad).map_err(io::Error::other)?;
    write_private_file(&known_bad_path(pid_file), &body, true).map_err(io::Error::other)
}

/// Forget the known-bad build and remove the retained copies, except the file
/// `keep` (the executable of a running image, which stays on disk while it
/// runs).
///
/// # Errors
/// A retained copy or the directory could not be removed (the known-bad
/// record is gone either way).
fn clear_known_bad(pid_file: &Path, keep: Option<&Path>) -> io::Result<()> {
    let _ = std::fs::remove_file(known_bad_path(pid_file));
    remove_preserved_builds_except(pid_file, keep)
}

/// Why `target` may not be handed over to, when it is the build the daemon of
/// `pid_file` already fell back from (its file is still the failed one). The
/// message names the operator's action. Checked by the coordinator before it
/// asks, and by the daemon before it accepts.
pub fn known_bad_refusal(pid_file: &Path, target: &Path) -> Option<String> {
    let known_bad = read_known_bad(pid_file)?;
    let current = BuildRecord::of_target(target).ok()?;
    known_bad.bad.same_build(&current).then(|| {
        format!(
            "{} is the build that already failed to start in place ({}); the daemon serves the \
             previous build in its place, so nothing was handed over: install a different build \
             at {} (any update of the file clears this), then rerun the activation",
            target.display(),
            known_bad.reason,
            known_bad.bad.path.display()
        )
    })
}

/// Whether the live daemon, which publishes the payload identity
/// `daemon_version`, is the retained previous build serving in place of the
/// build a client identifies itself by (`client_version`), because that build
/// failed to start in place ([`KnownBadBuild`]). Such a client keeps the
/// daemon: replacing it would only start the failed build's program again,
/// which execs the same retained build. Returns what to log when it is.
pub fn serves_in_place_of_known_bad(
    pid_file: &Path,
    daemon_version: &str,
    client_version: &str,
) -> Option<String> {
    let known_bad = read_known_bad(pid_file)?;
    let (dev, ino, len, mtime, mtime_nsec) = payload_binary_identity(client_version)?;
    if (dev, ino, len, mtime, mtime_nsec)
        != (
            known_bad.bad.dev,
            known_bad.bad.ino,
            known_bad.bad.len,
            known_bad.bad.mtime,
            known_bad.bad.mtime_nsec,
        )
    {
        return None;
    }
    let daemon_executable = crate::current_build::payload_identity_executable(daemon_version)?;
    same_path(&daemon_executable, &known_bad.good.path).then(|| {
        format!(
            "this client's build {} failed to start as the daemon in place ({}); the previous \
             build ({}) serves in its place until a different build is installed there, so the \
             daemon is kept",
            known_bad.bad.path.display(),
            known_bad.reason,
            known_bad.good.path.display()
        )
    })
}

/// The numeric file identity of a payload identity's `|bin:` part
/// (`<path>:<dev>:<ino>:<len>:<mtime>:<mtime nsec>`, Unix).
fn payload_binary_identity(payload_version: &str) -> Option<(u64, u64, u64, i64, i64)> {
    let (_, binary) = payload_version.split_once("|bin:")?;
    let binary = binary.split_once("|runtime-tools:").map_or(binary, |(binary, _)| binary);
    let mut fields = binary.rsplitn(6, ':');
    let mtime_nsec = fields.next()?.parse().ok()?;
    let mtime = fields.next()?.parse().ok()?;
    let len = fields.next()?.parse().ok()?;
    let ino = fields.next()?.parse().ok()?;
    let dev = fields.next()?.parse().ok()?;
    fields.next().filter(|path| !path.is_empty())?;
    Some((dev, ino, len, mtime, mtime_nsec))
}

/// How far a hand-over got. The record moves forward only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "kebab-case")]
pub enum ExecStage {
    /// The daemon took the request, the target ran, and it is draining.
    Accepted,
    /// The daemon refused the request and serves on unchanged.
    Refused { reason: String },
    /// The previous build is preserved and the exec is under way: the new
    /// image has not been ready yet.
    ExecPending,
    /// The new image passed every step of its start that can fall back and
    /// committed: from here it migrates the database and serves, and nothing
    /// runs the previous build again ([`commit`]).
    Committed,
    /// The new image is ready and serving.
    Serving,
    /// The target changed between its check and the exec (its file identity
    /// differs), so it was not exec'd: the daemon restarted its own build in
    /// place with the listeners and serves on. Nothing was handed over.
    Aborted { reason: String },
    /// The new image failed; the previous build is being exec'd back. Written
    /// before that exec, so it happens once.
    FallenBack { reason: String },
    /// The previous build is serving again after the new image failed.
    FallbackServing { reason: String },
}

/// The durable record of the last in-place hand-over of a daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecRecord {
    pub request_id: String,
    /// The daemon's pid (a restart by launchd after a crash changes it).
    pub pid: u32,
    pub target: PathBuf,
    /// The target's file identity when the daemon checked it ([`preflight`]).
    #[serde(default)]
    pub target_identity: Option<BuildRecord>,
    #[serde(default)]
    pub previous: Option<BuildRecord>,
    #[serde(flatten)]
    pub stage: ExecStage,
    pub updated_at_ms: i64,
}

/// Write `request` for the daemon of `pid_file`: a fresh id, now.
///
/// # Errors
/// The file cannot be written.
pub fn write_exec_request(pid_file: &Path, daemon_pid: u32, target: &Path) -> Result<ExecRequest> {
    write_exec_request_with(pid_file, daemon_pid, target, &ExecRuntime::default())
}

/// [`write_exec_request`], with the values the new image runs with
/// ([`ExecRuntime`]).
///
/// # Errors
/// The file cannot be written.
pub fn write_exec_request_with(
    pid_file: &Path,
    daemon_pid: u32,
    target: &Path,
    runtime: &ExecRuntime,
) -> Result<ExecRequest> {
    let request = ExecRequest {
        request_id: fresh_id(),
        requested_at_ms: now_ms(),
        daemon_pid,
        target: target.to_path_buf(),
        runtime: runtime.clone(),
    };
    let body = serde_json::to_vec(&request).context("encoding the in-place hand-over request")?;
    write_private_file(&exec_request_path(pid_file), &body, false)
        .context("writing the in-place hand-over request")?;
    Ok(request)
}

/// Read and remove the request for this daemon. `None` when there is none, it
/// is not this user's private file, it is stale, or it names another pid.
pub fn take_exec_request(pid_file: &Path) -> Option<ExecRequest> {
    let request: ExecRequest = take_fresh_request(
        &exec_request_path(pid_file),
        REQUEST_FRESH_FOR,
        |request: &ExecRequest| request.requested_at_ms,
        "in-place hand-over request",
    )?;
    (request.daemon_pid == std::process::id()).then_some(request)
}

fn write_state(pid_file: &Path, state: &ExecState) -> io::Result<()> {
    let body = serde_json::to_vec(state).map_err(io::Error::other)?;
    write_private_file(&exec_state_path(pid_file), &body, true).map_err(io::Error::other)
}

/// Read and remove the state an exec left for this process.
fn take_state(pid_file: &Path) -> Option<ExecState> {
    let state: ExecState = take_fresh_request(
        &exec_state_path(pid_file),
        STATE_FRESH_FOR,
        |state: &ExecState| state.requested_at_ms,
        "in-place hand-over state",
    )?;
    (state.pid == std::process::id()).then_some(state)
}

/// The record of the last hand-over of the daemon of `pid_file`, when it is
/// this user's private file and decodes.
pub fn read_exec_record(pid_file: &Path) -> Option<ExecRecord> {
    let body = read_own_private_file(&exec_record_path(pid_file)).ok()?.ok()?;
    serde_json::from_slice(&body).ok()
}

fn write_record(pid_file: &Path, record: &ExecRecord) -> io::Result<()> {
    let mut record = record.clone();
    record.updated_at_ms = now_ms();
    let body = serde_json::to_vec(&record).map_err(io::Error::other)?;
    write_private_file(&exec_record_path(pid_file), &body, true).map_err(io::Error::other)
}

fn fresh_id() -> String {
    use rand_core::RngCore as _;
    let mut bytes = [0u8; 12];
    rand_core::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

// ---------------------------------------------------------------------------
// The target
// ---------------------------------------------------------------------------

/// Why `target` may not be exec'd in place of a daemon on macOS, if it may
/// not. The macOS grants follow the code identity of the signed app bundle,
/// so the target must be the bundle's own daemon binary
/// (`<App>.app/Contents/Resources/cli/ah`, the program the LaunchAgent
/// registration names), updated in place; a path in the activation store or
/// the Nix store is another identity. The message names what the operator
/// does instead.
pub fn bundle_exec_target_refusal(
    target: &Path,
    activation_store: Option<&Path>,
) -> Option<String> {
    const ACTION: &str = "install or update the signed Agent Harbor app bundle in place \
         (its daemon binary is <App>.app/Contents/Resources/cli/ah, the program the \
         LaunchAgent registration names), then rerun the activation with \
         --daemon-bin <App>.app/Contents/Resources/cli/ah";
    let resolved = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let under = |root: &Path| {
        let root_resolved = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        target.starts_with(root)
            || resolved.starts_with(root)
            || target.starts_with(&root_resolved)
            || resolved.starts_with(&root_resolved)
    };
    let what = if activation_store.is_some_and(under) {
        Some("a path in the activation store")
    } else if under(Path::new("/nix/store")) {
        Some("a path in the Nix store")
    } else if !is_bundle_daemon_binary(target) {
        Some("not the daemon binary of an app bundle")
    } else {
        None
    }?;
    Some(format!(
        "on macOS the daemon is handed over in place (it execs the new build under the same \
         pid, so it stays launchd's job), and its macOS grants survive only an in-place update \
         of the signed app bundle; {} is {what}, so nothing was handed over: {ACTION}",
        target.display()
    ))
}

/// `<anything>.app/Contents/Resources/cli/ah`
/// (`ah_core::resident::autostart::is_app_bundle_daemon_binary`).
pub fn is_bundle_daemon_binary(path: &Path) -> bool {
    ah_core::resident::autostart::is_app_bundle_daemon_binary(path)
}

/// Why this daemon refuses to exec `target` in place, if it does. On macOS a
/// daemon that runs an app bundle's daemon binary never displaces the bundle
/// (the operator's decision of 2026-11-21): the target must be its own
/// program's path (an in-place update of the bundle it runs from) and pass
/// [`bundle_exec_target_refusal`]. A daemon that runs another build (a Mac
/// without the app bundle: a Nix-store or activation-store build) has no
/// bundle to displace and execs the coordinator's choice, as elsewhere.
pub fn daemon_exec_target_refusal(target: &Path, own_executable: &Path) -> Option<String> {
    if !cfg!(target_os = "macos") || !is_bundle_daemon_binary(own_executable) {
        return None;
    }
    if let Some(refusal) = bundle_exec_target_refusal(target, None) {
        return Some(refusal);
    }
    (!same_path(target, own_executable)).then(|| {
        format!(
            "on macOS the daemon execs only an in-place update of the app bundle it runs from \
             ({}); {} is another bundle, so nothing was handed over: install or update the \
             signed app bundle the daemon runs from, then rerun the activation",
            own_executable.display(),
            target.display()
        )
    })
}

/// Check that `target` is a regular executable file that runs: `target
/// --version` exits 0 within 30 seconds. Run before the daemon drains, so a
/// build that cannot start executing is refused while the daemon still serves.
/// Returns the file identity of the target that ran (the same before and
/// after the run), which is compared again right before the exec.
///
/// # Errors
/// What failed, for the record's refusal.
pub fn preflight(target: &Path) -> std::result::Result<BuildRecord, String> {
    let identity = BuildRecord::of_target(target)
        .map_err(|error| format!("{} cannot be read: {error}", target.display()))?;
    if identity.mode & 0o111 == 0 {
        return Err(format!("{} is not an executable file", target.display()));
    }
    run_version(target)?;
    match BuildRecord::of_target(target) {
        Ok(after) if after == identity => Ok(identity),
        _ => Err(format!(
            "{} changed while it was being checked",
            target.display()
        )),
    }
}

/// `target --version` exits 0 within 30 seconds.
fn run_version(target: &Path) -> std::result::Result<(), String> {
    let mut child = std::process::Command::new(target)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("{} does not start: {error}", target.display()))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(format!(
                    "`{} --version` failed with {status}",
                    target.display()
                ));
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "`{} --version` did not finish within 30 s",
                    target.display()
                ));
            }
            Err(error) => return Err(format!("waiting for {}: {error}", target.display())),
        }
    }
}

// ---------------------------------------------------------------------------
// Process state
// ---------------------------------------------------------------------------

/// How this image started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StartMode {
    /// Not from an in-place exec.
    Fresh,
    /// The new build, exec'd in place of the daemon.
    ExecTarget,
    /// The previous build, exec'd back after the new one failed.
    Fallback,
    /// The same build, exec'd again after a hand-over whose target changed
    /// between its check and the exec ([`ExecStage::Aborted`]).
    Restarted,
}

struct ProcessState {
    pid_file: Option<PathBuf>,
    /// This image's own executable, opened at startup: after an in-place
    /// update replaced the file at its path, this still reads the build that
    /// runs, which is what a hand-over preserves as the previous build.
    own_executable: Option<std::fs::File>,
    own_executable_path: Option<PathBuf>,
    /// The program the service manager starts that this image is, or stands
    /// in for: its own executable's path, except for a preserved copy run
    /// after a fallback, an aborted hand-over or in place of a known-bad
    /// build, which stands in for the hand-over's target (the bundle's
    /// daemon binary). What the daemon accepts as an in-place update of its
    /// own bundle ([`daemon_exec_target_refusal`]).
    program_path: Option<PathBuf>,
    /// This image runs the retained previous build in place of a known-bad
    /// build ([`KnownBadBuild`]).
    substitute: bool,
    /// Close-on-exec duplicates of every listening socket this daemon owns,
    /// kept for its whole life: an exec passes these, and they keep the
    /// sockets listening (connections queue) while the daemon drains.
    /// Keyed by role and bound path ([`ListenerKey`]).
    registered: Vec<(ListenerKey, OwnedFd)>,
    /// The descriptor each registered socket is served (accepted) through,
    /// by key: [`stop_accepting`] detaches it from the socket.
    serving: Vec<(ListenerKey, RawFd)>,
    /// Sockets passed by the exec that started this image, not taken yet.
    adopted: Vec<(ListenerKey, OwnedFd)>,
    mode: StartMode,
    request_id: Option<String>,
    /// The descriptors open when this image started, before anything else.
    inherited: Vec<RawFd>,
    report: Option<StartupReport>,
}

static STATE: Mutex<ProcessState> = Mutex::new(ProcessState {
    pid_file: None,
    own_executable: None,
    own_executable_path: None,
    program_path: None,
    substitute: false,
    registered: Vec::new(),
    serving: Vec::new(),
    adopted: Vec::new(),
    mode: StartMode::Fresh,
    request_id: None,
    inherited: Vec::new(),
    report: None,
});

static READY: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// Set once the daemon decided to exec in place: its sockets and PID file are
/// handed to the next image, not removed as a shutdown would.
static RETAIN_ENDPOINTS: AtomicBool = AtomicBool::new(false);

fn state() -> std::sync::MutexGuard<'static, ProcessState> {
    STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Keep the sockets and the PID file: this daemon execs in place, and the next
/// image serves them. Socket cleanups and PID-file removals consult
/// [`endpoints_retained`].
pub fn retain_endpoints() {
    RETAIN_ENDPOINTS.store(true, Ordering::SeqCst);
}

/// Whether [`retain_endpoints`] was called.
pub fn endpoints_retained() -> bool {
    RETAIN_ENDPOINTS.load(Ordering::SeqCst)
}

/// What [`startup`] found, for the daemon's log once logging runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartupReport {
    pub mode: StartMode,
    pub request_id: Option<String>,
    /// This image runs the retained previous build in place of a known-bad
    /// build ([`KnownBadBuild`]).
    #[serde(default)]
    pub substitute: bool,
    /// Roles adopted from the exec.
    pub adopted: Vec<PassedListener>,
    /// Descriptors open when the image started.
    pub inherited_fds: Vec<RawFd>,
    /// What happened, in words.
    pub notes: Vec<String>,
}

/// The first thing a daemon image does, before anything opens a descriptor
/// or can fail: note the descriptors it inherited, open its own executable,
/// and then
///
/// * take the [`ExecState`] an in-place exec left for this pid, adopting the
///   listening sockets it names (and arming the readiness watchdog when this
///   image is the new build), or
/// * when there is none but the record says a new build was exec'd and never
///   got ready (it died; launchd restarted the job), exec the previous build
///   ([`ExecStage::ExecPending`] → [`ExecStage::FallenBack`], recording the
///   failed build as known bad), or
/// * when this image is the known-bad build ([`KnownBadBuild`]: launchd
///   restarted the registered program after a fallback, after a crash or at
///   login), exec the retained previous build instead, as the same start; or
///   forget the known-bad build when another build was installed at its path.
///
/// Returns only when nothing is to be exec'd or that exec failed.
///
/// Every other descriptor is then made close-on-exec, so nothing this image
/// did not open itself reaches the sessions it starts or the next exec.
pub fn startup(pid_file: &Path) -> StartupReport {
    let inherited = open_descriptors();
    let mut notes = Vec::new();
    let own_path = std::env::current_exe().ok();
    let own_file = own_path.as_ref().and_then(|path| std::fs::File::open(path).ok());
    let own_identity = match (own_path.as_ref(), own_file.as_ref()) {
        (Some(path), Some(file)) => BuildRecord::of_open(path, file).ok(),
        _ => None,
    };
    {
        let mut st = state();
        st.pid_file = Some(pid_file.to_path_buf());
        st.own_executable = own_file;
        st.program_path = own_path.clone();
        st.own_executable_path = own_path;
        st.inherited = inherited.clone();
    }
    let mut adopted_report = Vec::new();
    let mut mode = StartMode::Fresh;
    let mut request_id = None;
    let state_present = exec_state_path(pid_file).symlink_metadata().is_ok();
    let taken = take_state(pid_file);
    if state_present && taken.is_none() {
        // Logging does not run yet: say it where the service manager keeps
        // the daemon's output.
        let note = format!(
            "an in-place hand-over state was left at {} but not honoured (not this user's \
             private file, stale, or for another pid); starting as a fresh daemon",
            exec_state_path(pid_file).display()
        );
        report(format_args!("{note}"));
        notes.push(note);
    }
    if let Some(exec_state) = taken {
        mode = if exec_state.fallback {
            StartMode::Fallback
        } else if exec_state.restart {
            StartMode::Restarted
        } else {
            StartMode::ExecTarget
        };
        request_id = Some(exec_state.request_id.clone());
        let mut st = state();
        if let Some(program) = exec_state.program.clone() {
            st.program_path = Some(program);
        }
        st.substitute = mode == StartMode::Fallback;
        for passed in &exec_state.listeners {
            match adopt_passed(&mut st, passed, &mut notes) {
                Some(adopted) => adopted_report.push(adopted),
                None => notes.push(format!(
                    "the {:?} listener passed as fd {} is not a listening socket; \
                     it is bound afresh",
                    passed.role, passed.fd
                )),
            }
        }
        st.mode = mode;
        st.request_id = request_id.clone();
        notes.push(format!(
            "started by an in-place exec as the {}",
            match mode {
                StartMode::Fallback => "previous build after a failed hand-over",
                StartMode::Restarted => "same build after a hand-over that did not exec",
                _ => "new build",
            }
        ));
    } else {
        if let Some(record) = read_exec_record(pid_file) {
            let pending_owner_alive = record.pid != std::process::id()
                && crate::pidfile::is_pid_alive(record.pid)
                && !crate::pidfile::is_zombie(record.pid);
            if record.stage == ExecStage::ExecPending && !pending_owner_alive {
                let reason = "the new build ended before it was ready; the daemon was restarted, \
                              and the previous build is run instead";
                report(format_args!("{reason}"));
                let error = exec_previous(pid_file, record, reason, Vec::new());
                notes.push(format!(
                    "a failed hand-over left the previous build to run, but it could not be \
                     exec'd ({error}); starting this build"
                ));
            }
        }
        if let Some(own_identity) = own_identity.as_ref() {
            notes.extend(start_beside_known_bad(pid_file, own_identity));
        }
        notes.extend(redirect_to_installed_bundle(pid_file));
    }
    let keep: Vec<RawFd> = {
        let st = state();
        st.adopted
            .iter()
            .chain(st.registered.iter())
            .map(|(_, fd)| fd.as_raw_fd())
            .chain(st.own_executable.iter().map(AsRawFd::as_raw_fd))
            .collect()
    };
    set_close_on_exec_except(&keep, &[]);
    if mode == StartMode::ExecTarget {
        // Until it is ready, the new build's endpoints are the previous
        // build's to take back if it fails: a failed start must not unlink
        // the sockets or remove the PID file on its way out.
        retain_endpoints();
        arm_ready_watchdog(ready_timeout());
    }
    let report = StartupReport {
        mode,
        request_id,
        substitute: state().substitute,
        adopted: adopted_report,
        inherited_fds: inherited,
        notes,
    };
    state().report = Some(report.clone());
    report
}

/// The known-bad check of a start that no exec state accompanies
/// ([`startup`]): this image, whose executable is `own`, is
///
/// * the known-bad build: exec the retained previous build in its place (no
///   return unless that fails, or the retained copy is gone or changed);
/// * the retained previous build itself (exec'd by the step above, or by a
///   fallback): it stands in for the known-bad build's program;
/// * neither, while the known-bad build's path now holds another build: the
///   record is obsolete and is cleared.
///
/// Returns the notes for the start report.
fn start_beside_known_bad(pid_file: &Path, own: &BuildRecord) -> Vec<String> {
    let mut notes = Vec::new();
    let Some(known_bad) = read_known_bad(pid_file) else {
        return notes;
    };
    if known_bad.bad.same_build(own) {
        let note = format!(
            "this build ({}) failed to start in place earlier ({}); running the retained \
             previous build {} in its place",
            known_bad.bad.path.display(),
            known_bad.reason,
            known_bad.good.path.display()
        );
        report(format_args!("{note}"));
        let error = exec_retained(pid_file, &known_bad);
        let note = format!(
            "the retained previous build could not be run in place of this failed build \
             ({error}); starting the failed build"
        );
        report(format_args!("{note}"));
        notes.push(note);
        return notes;
    }
    if known_bad.good.same_build(own) && same_path(&known_bad.good.path, &own.path) {
        let note = format!(
            "running as the retained previous build in place of the build at {}, which failed \
             to start in place ({})",
            known_bad.bad.path.display(),
            known_bad.reason
        );
        report(format_args!("{note}"));
        notes.push(note);
        let mut st = state();
        st.program_path = Some(known_bad.bad.path.clone());
        st.substitute = true;
        return notes;
    }
    let installed = BuildRecord::of_target(&known_bad.bad.path).ok();
    if !installed.is_some_and(|installed| known_bad.bad.same_build(&installed)) {
        notes.push(format!(
            "another build was installed at {} since it failed to start in place; the \
             known-bad record and the retained previous build are cleared",
            known_bad.bad.path.display()
        ));
        let _ = clear_known_bad(pid_file, Some(&own.path));
    }
    notes
}

/// Never displace the bundle (operator decision of 2026-11-21,
/// `specs/Computer-Use/Computer-Use.md` beside decision D6), daemon-side: a
/// fresh start of a build that is not an app bundle's daemon binary (a
/// LaunchAgent another installer wrote, such as nix-darwin's, naming a
/// Nix-store `ah`), on a Mac where the Agent Harbor app bundle is installed,
/// execs the bundle's daemon binary in place, as the same start (same pid,
/// arguments and inherited descriptors, so it stays launchd's job), before
/// anything is bound. Bounded: a bundle binary never redirects, nor does a
/// preserved copy standing in for one, and an installed bundle binary that is
/// the known-bad build ([`KnownBadBuild`]) is not exec'd. With no bundle
/// installed nothing changes. Returns only when nothing is exec'd or the exec
/// failed; the notes say which.
fn redirect_to_installed_bundle(pid_file: &Path) -> Vec<String> {
    let mut notes = Vec::new();
    let (program, substitute) = {
        let st = state();
        (st.program_path.clone(), st.substitute)
    };
    if substitute {
        return notes;
    }
    let Some(dirs) = bundle_redirect_dirs() else {
        return notes;
    };
    let Some(bundle) = bundle_redirect_target(pid_file, program.as_deref(), &dirs) else {
        return notes;
    };
    let note = format!(
        "this daemon was started from {}, which is not the Agent Harbor app bundle's daemon \
         binary, while the app bundle is installed; running its daemon binary {} in place \
         (a daemon never displaces the bundle)",
        program
            .as_deref()
            .map_or_else(|| "an unknown program".into(), |p| p.display().to_string()),
        bundle.display()
    );
    report(format_args!("{note}"));
    let argv = argv_for(&bundle);
    let env = exec_environment(&bundle, true);
    let error = execve(&bundle, &argv, &env);
    let note = format!(
        "the app bundle's daemon binary {} could not be run in place ({error}); starting this \
         build",
        bundle.display()
    );
    report(format_args!("{note}"));
    notes.push(note);
    notes
}

/// Where the bundle redirect looks for an installed app bundle: the test hook
/// ([`TEST_APP_BUNDLE_DIRS_ENV`]) when set; otherwise, where the daemon is
/// started through launchd (macOS, outside the test harness), the host's
/// application directories; otherwise nowhere (`None`).
fn bundle_redirect_dirs() -> Option<Vec<PathBuf>> {
    if let Some(dirs) = std::env::var_os(TEST_APP_BUNDLE_DIRS_ENV) {
        return Some(std::env::split_paths(&dirs).collect());
    }
    if !ah_core::resident::launchd_route_applies_here() {
        return None;
    }
    ah_core::resident::autostart::AutostartPaths::from_env()
        .ok()
        .map(|paths| paths.macos_app_bundle_dirs)
}

/// The bundle redirect's decision for an image running as `program`, with an
/// app bundle looked for in `dirs`: the installed bundle daemon binary to
/// exec, or `None` when `program` is a bundle binary, none is installed, or
/// the installed one is the known-bad build of `pid_file`.
pub fn bundle_redirect_target(
    pid_file: &Path,
    program: Option<&Path>,
    dirs: &[PathBuf],
) -> Option<PathBuf> {
    if program.is_some_and(is_bundle_daemon_binary) {
        return None;
    }
    let bundle = ah_core::resident::autostart::installed_macos_app_bundle_daemon_in(dirs)?;
    if program.is_some_and(|program| same_path(program, &bundle)) {
        return None;
    }
    if let (Some(known_bad), Ok(installed)) =
        (read_known_bad(pid_file), BuildRecord::of_target(&bundle))
    {
        if known_bad.bad.same_build(&installed) {
            return None;
        }
    }
    Some(bundle)
}

/// Exec the retained previous build a [`KnownBadBuild`] names, as the same
/// start of the daemon (same arguments, the inherited descriptors, no exec
/// state). Only a regular file inside the owner-only [`previous_build_dir`]
/// whose identity is still the recorded one is exec'd. Returns only on
/// failure.
fn exec_retained(pid_file: &Path, known_bad: &KnownBadBuild) -> io::Error {
    if let Err(error) = check_private_dir(&previous_build_dir(pid_file)) {
        return error;
    }
    if known_bad.good.path.parent() != Some(previous_build_dir(pid_file).as_path()) {
        return io::Error::other(format!(
            "the retained build {} is not in {}",
            known_bad.good.path.display(),
            previous_build_dir(pid_file).display()
        ));
    }
    if let Err(error) = known_bad.good.still_on_disk() {
        return error;
    }
    if known_bad.good.same_build(&known_bad.bad) {
        return io::Error::other("the retained build is the failed build");
    }
    let argv = argv_for(&known_bad.good.path);
    let env = exec_environment(&known_bad.good.path, true);
    execve(&known_bad.good.path, &argv, &env)
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

/// What [`startup`] found, once it ran in this process.
pub fn startup_report() -> Option<StartupReport> {
    state().report.clone()
}

/// Take ownership of the listening socket `passed` names, keyed by where it is
/// bound (`getsockname(2)`; the state's `path`, absent from an older image's,
/// only names it): it is adopted (for [`take_listener`]) and registered (for
/// the next exec, or a fallback before this image is ready). `None` when the
/// descriptor is not a listening socket.
fn adopt_passed(
    st: &mut ProcessState,
    passed: &PassedListener,
    notes: &mut Vec<String>,
) -> Option<PassedListener> {
    let fd = adopt_descriptor(passed.fd).ok()?;
    let bound = bound_unix_path(fd.as_raw_fd());
    if passed.path.is_some() && passed.path != bound {
        notes.push(format!(
            "the {:?} listener passed as fd {} is named {:?} but bound to {:?}; \
             it is keyed by where it is bound",
            passed.role, passed.fd, passed.path, bound
        ));
    }
    let key = (passed.role, bound.clone());
    if let Ok(dup) = dup_cloexec(fd.as_raw_fd()) {
        upsert(&mut st.registered, key.clone(), dup);
    }
    st.adopted.push((key, fd));
    Some(PassedListener {
        path: bound,
        ..passed.clone()
    })
}

/// The roles of the passed sockets not taken yet.
pub fn adopted_roles() -> Vec<ListenerRole> {
    state().adopted.iter().map(|((role, _), _)| *role).collect()
}

/// The keys of the passed sockets not taken yet.
pub fn adopted_listeners() -> Vec<ListenerKey> {
    state().adopted.iter().map(|(key, _)| key.clone()).collect()
}

/// Whether the exec passed a socket of `role` bound at `path` that is not
/// taken yet ([`take_listener`]).
pub fn adopted_listener_at(role: ListenerRole, path: &Path) -> bool {
    state().adopted.iter().any(|(key, _)| key_matches(key, role, Some(path)))
}

fn ready_timeout() -> Duration {
    std::env::var(READY_TIMEOUT_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_READY_TIMEOUT)
}

/// The program this image runs as ([`startup`]): its executable's path, or
/// for a preserved copy the bundle path it stands in for. `None` before
/// [`startup`] ran in this process.
pub fn program_path() -> Option<PathBuf> {
    state().program_path.clone()
}

/// The app bundle daemon binary the live daemon of `pid_file` runs as, when
/// it runs one: the executable its payload identity names
/// (`daemon_version`), or, for the retained previous build serving in place
/// of a known-bad build ([`KnownBadBuild`]), the bundle path that build
/// stands in for.
pub fn daemon_bundle_program(pid_file: &Path, daemon_version: &str) -> Option<PathBuf> {
    let executable = crate::current_build::payload_identity_executable(daemon_version)?;
    if is_bundle_daemon_binary(&executable) {
        return Some(executable);
    }
    let known_bad = read_known_bad(pid_file)?;
    (same_path(&executable, &known_bad.good.path) && is_bundle_daemon_binary(&known_bad.bad.path))
        .then_some(known_bad.bad.path)
}

/// Why a client must keep the live daemon of `pid_file` instead of replacing
/// it, under the operator's decision of 2026-11-21 ("never displace the
/// bundle"): the daemon runs an app bundle's daemon binary
/// ([`daemon_bundle_program`]) and the build the client would put in its
/// place, `candidate`, is not one (a Nix-store or activation-store build).
/// Returns what to log when it must.
pub fn app_bundle_keep_reason(
    pid_file: &Path,
    daemon_version: &str,
    candidate: Option<&Path>,
) -> Option<String> {
    if candidate.is_some_and(is_bundle_daemon_binary) {
        return None;
    }
    let bundle = daemon_bundle_program(pid_file, daemon_version)?;
    Some(format!(
        "the live daemon runs the Agent Harbor app bundle's daemon binary ({}), and this client's \
         build ({}) is not an app bundle's: a client never replaces the bundle's daemon with \
         another build, whose identity the macOS desktop grants do not follow; the daemon is kept",
        bundle.display(),
        candidate.map_or_else(|| "unknown".to_string(), |c| c.display().to_string())
    ))
}

/// How this image started ([`startup`]).
pub fn start_mode() -> StartMode {
    state().mode
}

/// The descriptors open when this image started ([`startup`]).
pub fn inherited_descriptors() -> Vec<RawFd> {
    state().inherited.clone()
}

/// Take the listening socket of `role` the exec passed, if it passed one: for
/// a Unix-domain socket the one bound at `path` (as the descriptor itself
/// says, `getsockname(2)`), and never one bound elsewhere; with `path` `None`
/// one not bound to a path (a TCP listener).
///
/// AD-AREQ10: an image that predates `run/` passes its task-manager socket at
/// the transition path; taking it for `run/` would leave `run/` unbound while
/// the PID file names it.
pub fn take_listener(role: ListenerRole, path: Option<&Path>) -> Option<OwnedFd> {
    let mut st = state();
    let index = st.adopted.iter().position(|(key, _)| key_matches(key, role, path))?;
    Some(st.adopted.remove(index).1)
}

/// Whether `key` is `role` bound at `path` (`None`: bound to no path).
fn key_matches(key: &ListenerKey, role: ListenerRole, path: Option<&Path>) -> bool {
    key.0 == role
        && match (key.1.as_deref(), path) {
            (None, None) => true,
            (Some(bound), Some(path)) => bound_for(bound, path),
            _ => false,
        }
}

/// Whether a socket whose `getsockname(2)` path is `bound` serves `path`.
///
/// Either it was bound at `path` itself, or it was bound the way
/// `ah_ipc::IpcListener::bind_owner_only` binds every daemon socket: at
/// `<dir>/.<random>/s`, a private staging directory beside the final path,
/// then linked to `path` in `<dir>` and the staging name removed. The kernel
/// keeps reporting the staging path, so for such a socket the check is the
/// directory it was bound in. That is enough to tell the daemon's sockets
/// apart: no two sockets of one role share a directory (an `AH_HOME`
/// daemon's two task-manager sockets are in `$AH_HOME` and `$AH_HOME/run/`,
/// `specs/Auto-Daemonization.md` AD-AREQ10).
fn bound_for(bound: &Path, path: &Path) -> bool {
    if ah_core::task_manager_wire::same_socket_path(bound, path) {
        return true;
    }
    let staging_dir = bound.parent();
    let staged = bound.file_name() == Some(std::ffi::OsStr::new("s"))
        && staging_dir
            .and_then(Path::file_name)
            .is_some_and(|name| name.as_bytes().first() == Some(&b'.'));
    let same_dir = |a: &Path, b: &Path| {
        a == b
            || matches!(
                (std::fs::canonicalize(a), std::fs::canonicalize(b)),
                (Ok(a), Ok(b)) if a == b
            )
    };
    staged
        && match (staging_dir.and_then(Path::parent), path.parent()) {
            (Some(bound_dir), Some(dir)) => same_dir(bound_dir, dir),
            _ => false,
        }
}

/// Replace the entry of `key` in `entries` in place, or append one: the order
/// of registration is the order an exec passes the sockets in.
fn upsert<T>(entries: &mut Vec<(ListenerKey, T)>, key: ListenerKey, value: T) {
    match entries.iter_mut().find(|(k, _)| *k == key) {
        Some(entry) => entry.1 = value,
        None => entries.push((key, value)),
    }
}

/// The path a Unix-domain socket is bound to (`getsockname(2)`); `None` for
/// any other descriptor.
fn bound_unix_path(fd: RawFd) -> Option<PathBuf> {
    // SAFETY: `fd` is open for the duration of this call (the caller holds
    // it); the borrow is only duplicated.
    let dup = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned().ok()?;
    let listener = std::os::unix::net::UnixListener::from(dup);
    let address = listener.local_addr().ok()?;
    address.as_pathname().map(Path::to_path_buf)
}

/// Record a listening socket this daemon owns, so an in-place exec passes it
/// (a close-on-exec duplicate is kept). Sockets are keyed by role and bound
/// path ([`ListenerKey`]): one of the same key is replaced in place, and two
/// sockets of one role bound at different paths are both kept, and both
/// stop accepting before an exec ([`stop_accepting`]).
///
/// # Errors
/// The descriptor cannot be duplicated.
pub fn register_listener(role: ListenerRole, fd: BorrowedFd<'_>) -> io::Result<()> {
    let dup = dup_cloexec(fd.as_raw_fd())?;
    let key = (role, bound_unix_path(fd.as_raw_fd()));
    let mut st = state();
    upsert(&mut st.registered, key.clone(), dup);
    upsert(&mut st.serving, key, fd.as_raw_fd());
    Ok(())
}

/// Close this daemon's duplicates of its listening sockets
/// ([`register_listener`]): it stops without an in-place exec, so nothing
/// will pass them on.
///
/// The duplicates keep each socket listening after its server closed its own
/// descriptor, up to the process's exit. A daemon that drains for a
/// hand-over releases its PID file and instance lock before its runtime's
/// teardown ends, and its successor binds the REST port at once: the
/// duplicate made that bind fail with `EADDRINUSE`, and every hand-over of
/// the 0.6.24 and 0.6.25 rollouts ended with the successor exiting 1 (issue
/// `2026-12-06-a-hand-overs-successor-exits-1-after-commit-and-leaves-no-trace-of-why`).
/// So the shutdown releases them when its servers stop, before the PID file.
pub fn release_listeners() {
    let released = {
        let mut st = state();
        st.serving.clear();
        std::mem::take(&mut st.registered)
    };
    // Closed outside the lock.
    drop(released);
}

/// Stop accepting on every registered socket without closing it and without
/// touching the connections already accepted: the descriptor each accept
/// loop serves is replaced (`dup2(2)`) by an unconnected, unbound socket, on
/// which no connection ever arrives. The sockets stay listening through the
/// duplicates the exec passes, so new connections wait in their listen queues
/// for the next image. Aborting the accept loops instead would leave tasks
/// they spawned accepting, or make a server close connections it had accepted
/// but not yet read.
pub fn stop_accepting() {
    let (serving, registered): (RoleDescriptors, RoleDescriptors) = {
        let mut st = state();
        let registered =
            st.registered.iter().map(|(key, fd)| (key.clone(), fd.as_raw_fd())).collect();
        (st.serving.drain(..).collect(), registered)
    };
    for ((role, path), fd) in serving {
        // Only a descriptor that still refers to the registered socket: one
        // its listener closed meanwhile may have been reused for anything.
        let still_the_socket = registered
            .iter()
            .find(|((r, p), _)| *r == role && *p == path)
            .is_some_and(|(_, dup)| same_open_socket(fd, *dup));
        if !still_the_socket {
            continue;
        }
        // SAFETY: socket(2) creates a descriptor this function owns; dup2(2)
        // atomically replaces `fd` (which the accept loop's listener owns and
        // will close) with it; the temporary is closed after.
        unsafe {
            let dummy = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
            if dummy == -1 {
                report(format_args!(
                    "could not stop accepting on the {role:?} socket"
                ));
                continue;
            }
            if libc::dup2(dummy, fd) == -1 {
                report(format_args!(
                    "could not stop accepting on the {role:?} socket"
                ));
            }
            set_cloexec(fd, true);
            libc::close(dummy);
        }
    }
}

/// The roles of the listening sockets an exec would pass now.
pub fn registered_roles() -> Vec<ListenerRole> {
    state().registered.iter().map(|((role, _), _)| *role).collect()
}

/// The keys of the listening sockets an exec would pass now, in the order it
/// passes them.
pub fn registered_listeners() -> Vec<ListenerKey> {
    state().registered.iter().map(|(key, _)| key.clone()).collect()
}

/// The image is ready (serving): record it, disarm the readiness watchdog,
/// and close passed sockets nothing took. The new build of a hand-over that
/// serves removes the preserved previous build and any known-bad record (a
/// different build serves now). A previous build serving after a fallback
/// keeps its preserved copy: it runs from it, the sessions it starts run it
/// through `AH_BIN`, and launchd's later starts of the failed build exec it
/// ([`KnownBadBuild`]).
pub fn mark_ready() {
    {
        let (lock, cvar) = &READY;
        *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
        cvar.notify_all();
    }
    // The endpoints are this image's own now ([`startup`] kept them for a
    // fallback while it was not ready).
    RETAIN_ENDPOINTS.store(false, Ordering::SeqCst);
    let (pid_file, mode, request_id, substitute, own_path) = {
        let mut st = state();
        // A passed socket nothing took is closed, its registered duplicate
        // too, so it does not listen on with nobody accepting (clients would
        // wait in its queue). By key: of two task-manager sockets, only the
        // one not taken.
        let untaken: Vec<ListenerKey> = st.adopted.iter().map(|(key, _)| key.clone()).collect();
        st.adopted.clear();
        st.registered.retain(|(key, _)| !untaken.contains(key));
        (
            st.pid_file.clone(),
            st.mode,
            st.request_id.clone(),
            st.substitute,
            st.own_executable_path.clone(),
        )
    };
    let Some(pid_file) = pid_file else {
        return;
    };
    let Some(mut record) = read_exec_record(&pid_file) else {
        return;
    };
    if request_id.as_deref().is_some_and(|id| id != record.request_id) {
        return;
    }
    let next = match (&record.stage, mode) {
        (ExecStage::ExecPending | ExecStage::Committed, StartMode::ExecTarget) => {
            Some(ExecStage::Serving)
        }
        (ExecStage::FallenBack { reason }, StartMode::Fallback) => {
            Some(ExecStage::FallbackServing {
                reason: reason.clone(),
            })
        }
        // The previous build the fallback exec'd started without the exec
        // state (it was stale when the image came up: the first exec of a
        // freshly copied binary can take that long on macOS) and found itself
        // to be the retained build serving in place of the failed one
        // ([`start_beside_known_bad`]): the fallback is serving all the same.
        (ExecStage::FallenBack { reason }, StartMode::Fresh)
            if substitute
                && record.previous.as_ref().is_some_and(|previous| {
                    own_path.as_deref().is_some_and(|own| same_path(own, &previous.path))
                }) =>
        {
            Some(ExecStage::FallbackServing {
                reason: reason.clone(),
            })
        }
        _ => None,
    };
    if let Some(next) = next {
        // The new build serves: its preserved previous build and any
        // known-bad record go first, so whoever sees `serving` (the
        // coordinator, a test) finds them gone. A copy that cannot be removed
        // does not hold the record back (the image serves either way): it is
        // reported here, and the next hand-over's preservation removes it.
        if mode == StartMode::ExecTarget {
            test_slow_cleanup();
            if let Err(error) = clear_known_bad(&pid_file, None) {
                report(format_args!(
                    "could not remove the preserved previous build {}: {error}; the next hand-over \
                     removes it",
                    previous_build_dir(&pid_file).display()
                ));
            }
        }
        record.stage = next;
        record.pid = std::process::id();
        if let Err(error) = write_record(&pid_file, &record) {
            report(format_args!(
                "could not record the in-place hand-over as serving: {error}"
            ));
        }
    }
}

/// The new build commits its hand-over: it passed every step of its start
/// that can still run the previous build instead, and what follows (applying
/// its database migrations, then serving) must not be undone by running the
/// previous build, which could refuse the migrated database
/// (`specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)", step 6;
/// DBISO-AREQ1). Records [`ExecStage::Committed`] and disarms the readiness
/// watchdog; a later failure of this image is not replaced by a fallback
/// ([`fall_back_now`] runs only while the record is
/// [`ExecStage::ExecPending`], as does the start's check after a crash).
/// Nothing happens in an image that is not the new build of a pending
/// hand-over.
pub fn commit() {
    let (pid_file, mode, request_id) = {
        let st = state();
        (st.pid_file.clone(), st.mode, st.request_id.clone())
    };
    if mode != StartMode::ExecTarget {
        return;
    }
    {
        let (lock, cvar) = &READY;
        *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
        cvar.notify_all();
    }
    let Some(pid_file) = pid_file else {
        return;
    };
    let Some(mut record) = read_exec_record(&pid_file) else {
        return;
    };
    if record.stage != ExecStage::ExecPending || Some(&record.request_id) != request_id.as_ref() {
        return;
    }
    record.stage = ExecStage::Committed;
    record.pid = std::process::id();
    if let Err(error) = write_record(&pid_file, &record) {
        report(format_args!(
            "could not record the in-place hand-over as committed: {error}"
        ));
    }
}

fn arm_ready_watchdog(budget: Duration) {
    let spawned =
        std::thread::Builder::new()
            .name("ah-exec-ready-watchdog".into())
            .spawn(move || {
                let (lock, cvar) = &READY;
                let guard = lock.lock().unwrap_or_else(|p| p.into_inner());
                let (guard, _) = cvar
                    .wait_timeout_while(guard, budget, |ready| !*ready)
                    .unwrap_or_else(|p| p.into_inner());
                if *guard {
                    return;
                }
                drop(guard);
                let reason = format!("the new build was not ready within {budget:?}");
                report(format_args!(
                    "{reason}; running the previous build in place"
                ));
                let error = fall_back_now(&reason);
                report(format_args!("the previous build could not be run: {error}"));
            });
    if let Err(error) = spawned {
        report(format_args!(
            "could not start the readiness watchdog of the hand-over: {error}"
        ));
    }
}

/// Test hook ([`TEST_FAULT_ENV`]), for the image started as the new build only.
///
/// # Errors
/// `fail-startup`: the start fails.
pub fn test_fault_before_ready() -> Result<()> {
    if start_mode() != StartMode::ExecTarget {
        return Ok(());
    }
    let fault =
        std::env::var(TEST_FAULT_ENV)
            .ok()
            .and_then(|fault| match fault.strip_prefix("file:") {
                Some(path) => {
                    std::fs::read_to_string(path).ok().map(|fault| fault.trim().to_string())
                }
                None => Some(fault),
            });
    match fault.as_deref() {
        Some("fail-startup") => {
            bail!("in-place hand-over fault injection: the new build fails to start")
        }
        Some("hang-before-ready") => loop {
            std::thread::sleep(Duration::from_secs(3600));
        },
        Some("abort-before-ready") => {
            report(format_args!(
                "in-place hand-over fault injection: the new build dies"
            ));
            std::process::abort();
        }
        _ => Ok(()),
    }
}

/// The new build cannot become ready (its start failed): exec the previous
/// build in place, with the listening sockets, once. Returns only when this
/// image is not a new build of a pending hand-over, or that exec failed.
pub fn fall_back_now(reason: &str) -> io::Error {
    if start_mode() == StartMode::ExecTarget {
        // The failed image may already serve some of its sockets (its start
        // got that far): stop accepting before anything else.
        stop_accepting();
    }
    let (pid_file, mode, request_id, listeners) = {
        let st = state();
        let listeners = st
            .registered
            .iter()
            .filter_map(|(key, fd)| dup_cloexec(fd.as_raw_fd()).ok().map(|dup| (key.clone(), dup)))
            .collect::<Vec<_>>();
        (
            st.pid_file.clone(),
            st.mode,
            st.request_id.clone(),
            listeners,
        )
    };
    if mode != StartMode::ExecTarget {
        return io::Error::other("this image is not the new build of an in-place hand-over");
    }
    let Some(pid_file) = pid_file else {
        return io::Error::other("no PID file is known to this image");
    };
    let Some(record) = read_exec_record(&pid_file) else {
        return io::Error::other("the in-place hand-over record is missing");
    };
    if record.stage != ExecStage::ExecPending || Some(&record.request_id) != request_id.as_ref() {
        return io::Error::other(format!(
            "the in-place hand-over is not pending (stage {:?}); nothing to fall back to",
            record.stage
        ));
    }
    // Give the requests it accepted before it stopped accepting a moment to
    // be answered before the exec ends them.
    std::thread::sleep(FALLBACK_SETTLE);
    exec_previous(&pid_file, record, reason, listeners)
}

/// A request the daemon accepted, with the identity of the target it checked
/// ([`preflight`]), which the exec compares again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedExec {
    pub request: ExecRequest,
    pub target_identity: BuildRecord,
}

/// Accept `request`: the daemon drains next.
///
/// # Errors
/// The record cannot be written.
fn record_accepted(pid_file: &Path, accepted: &AcceptedExec) -> io::Result<()> {
    write_record(
        pid_file,
        &ExecRecord {
            request_id: accepted.request.request_id.clone(),
            pid: std::process::id(),
            target: accepted.request.target.clone(),
            target_identity: Some(accepted.target_identity.clone()),
            previous: None,
            stage: ExecStage::Accepted,
            updated_at_ms: 0,
        },
    )
}

/// Refuse `request`; the daemon serves on.
///
/// # Errors
/// The record cannot be written.
pub fn record_refused(pid_file: &Path, request: &ExecRequest, reason: &str) -> io::Result<()> {
    write_record(
        pid_file,
        &ExecRecord {
            request_id: request.request_id.clone(),
            pid: std::process::id(),
            target: request.target.clone(),
            target_identity: None,
            previous: None,
            stage: ExecStage::Refused {
                reason: reason.to_string(),
            },
            updated_at_ms: 0,
        },
    )
}

/// Take `request` and decide it: `Ok` when this daemon execs it (the record
/// says [`ExecStage::Accepted`]), `Err(reason)` when it refuses (the record
/// says so). Run before the daemon drains. A daemon running a preserved copy
/// (after a fallback or in place of a known-bad build) accepts an update of
/// the program it stands in for, never the known-bad build again.
///
/// # Errors
/// The refusal reason.
pub fn accept_or_refuse(
    pid_file: &Path,
    request: &ExecRequest,
) -> std::result::Result<AcceptedExec, String> {
    let program = state().program_path.clone();
    let decision = match program {
        None => Err(
            "this daemon cannot name its own executable, so it cannot preserve itself as the \
             previous build"
                .to_string(),
        ),
        Some(program) => match daemon_exec_target_refusal(&request.target, &program)
            .or_else(|| known_bad_refusal(pid_file, &request.target))
        {
            Some(refusal) => Err(refusal),
            None => preflight(&request.target).map(|target_identity| AcceptedExec {
                request: request.clone(),
                target_identity,
            }),
        },
    };
    let written = match &decision {
        Ok(accepted) => record_accepted(pid_file, accepted),
        Err(reason) => record_refused(pid_file, request, reason),
    };
    if let Err(error) = written {
        report(format_args!(
            "could not write the in-place hand-over record: {error}"
        ));
    }
    decision
}

/// Why [`exec_with_listeners`] did not exec.
enum ExecFailure {
    /// The program is not the file that was checked: nothing was exec'd.
    Changed(String),
    /// Writing the state or `execve(2)` failed.
    Failed(io::Error),
}

/// Exec the accepted target in place of this (drained) daemon, passing the
/// registered listening sockets. Preserves this image's executable first as
/// the previous build and records [`ExecStage::ExecPending`] durably. Right
/// before `execve` the target's identity is compared with the one checked: a
/// changed target is not exec'd, and this image restarts its own build in
/// place instead ([`ExecStage::Aborted`]). When the exec fails, execs that
/// preserved previous build ([`ExecStage::FallenBack`]). Returns only when
/// that failed too.
pub fn exec_into(pid_file: &Path, accepted: &AcceptedExec) -> io::Error {
    let request = &accepted.request;
    let own = {
        let st = state();
        st.own_executable.as_ref().map(|file| file.try_clone())
    };
    let own = match own {
        Some(Ok(file)) => file,
        Some(Err(error)) => return error,
        None => return io::Error::other("this image did not open its own executable at startup"),
    };
    let previous = match preserve_previous_build(pid_file, &own) {
        Ok(previous) => previous,
        Err(error) => {
            return io::Error::other(format!(
                "could not preserve the running build as the previous one: {error}"
            ));
        }
    };
    let mut record = ExecRecord {
        request_id: request.request_id.clone(),
        pid: std::process::id(),
        target: request.target.clone(),
        target_identity: Some(accepted.target_identity.clone()),
        previous: Some(previous.clone()),
        stage: ExecStage::ExecPending,
        updated_at_ms: 0,
    };
    if let Err(error) = write_record(pid_file, &record) {
        return error;
    }
    let listeners = registered_duplicates();
    let failure = exec_with_listeners(
        pid_file,
        &request.target,
        &request.request_id,
        ExecKind::Target(&accepted.target_identity, &request.runtime),
        &listeners,
    );
    match failure {
        ExecFailure::Changed(reason) => {
            report(format_args!(
                "{reason}; it was not exec'd, and this build is restarted in place"
            ));
            record.stage = ExecStage::Aborted { reason };
            if let Err(error) = write_record(pid_file, &record) {
                return error;
            }
            match exec_with_listeners(
                pid_file,
                &previous.path,
                &request.request_id,
                ExecKind::Restart(&request.target),
                &listeners,
            ) {
                ExecFailure::Changed(reason) => io::Error::other(reason),
                ExecFailure::Failed(error) => error,
            }
        }
        ExecFailure::Failed(error) => {
            report(format_args!(
                "exec of {} failed ({error}); running the previous build in place",
                request.target.display()
            ));
            exec_previous(
                pid_file,
                record,
                &format!("the exec of {} failed: {error}", request.target.display()),
                listeners,
            )
        }
    }
}

/// The [`ExecState`] entries of `listeners`, in their order (the order of
/// registration).
fn passed_listeners(listeners: &[(ListenerKey, OwnedFd)]) -> Vec<PassedListener> {
    listeners
        .iter()
        .map(|((role, path), fd)| PassedListener {
            role: *role,
            fd: fd.as_raw_fd(),
            path: path.clone(),
        })
        .collect()
}

/// Close-on-exec duplicates of the registered listening sockets, by key.
fn registered_duplicates() -> Vec<(ListenerKey, OwnedFd)> {
    let st = state();
    st.registered
        .iter()
        .filter_map(|(key, fd)| dup_cloexec(fd.as_raw_fd()).ok().map(|dup| (key.clone(), dup)))
        .collect()
}

/// Exec the previous build the record names, once: the record moves to
/// [`ExecStage::FallenBack`] first, durably, and the failed target is recorded
/// as known bad ([`KnownBadBuild`]) with the preserved copy as the retained
/// previous build, so later starts of the target's program run that copy.
fn exec_previous(
    pid_file: &Path,
    mut record: ExecRecord,
    reason: &str,
    listeners: Vec<(ListenerKey, OwnedFd)>,
) -> io::Error {
    let Some(previous) = record.previous.clone() else {
        return io::Error::other("the hand-over record names no previous build");
    };
    if let Err(error) = previous.still_on_disk() {
        return error;
    }
    record.stage = ExecStage::FallenBack {
        reason: reason.to_string(),
    };
    record.pid = std::process::id();
    if let Err(error) = write_record(pid_file, &record) {
        return error;
    }
    let bad = record
        .target_identity
        .clone()
        .or_else(|| BuildRecord::of_target(&record.target).ok());
    match bad {
        Some(bad) if !bad.same_build(&previous) => {
            let known_bad = KnownBadBuild {
                bad,
                good: previous.clone(),
                reason: reason.to_string(),
                request_id: record.request_id.clone(),
                recorded_at_ms: now_ms(),
            };
            if let Err(error) = write_known_bad(pid_file, &known_bad) {
                report(format_args!(
                    "could not record the failed build as known bad ({error}); a later start \
                     of {} runs it again",
                    record.target.display()
                ));
            }
        }
        _ => report(format_args!(
            "the failed build at {} cannot be identified; a later start of it is not \
             redirected to the previous build",
            record.target.display()
        )),
    }
    match exec_with_listeners(
        pid_file,
        &previous.path,
        &record.request_id,
        ExecKind::Fallback(&record.target),
        &listeners,
    ) {
        ExecFailure::Changed(reason) => io::Error::other(reason),
        ExecFailure::Failed(error) => error,
    }
}

/// What [`exec_with_listeners`] execs.
#[derive(Clone, Copy)]
enum ExecKind<'a> {
    /// The new build, which must still be the file checked, with the values
    /// the activation published for it.
    Target(&'a BuildRecord, &'a ExecRuntime),
    /// The preserved previous build after a failed hand-over, standing in for
    /// the target's program.
    Fallback(&'a Path),
    /// The preserved copy of this same build after a hand-over that did not
    /// exec, standing in for the target's program.
    Restart(&'a Path),
}

/// Write the state for the next image, make every descriptor but `listeners`
/// close-on-exec (and `listeners` inheritable), and exec `program` with this
/// process's arguments. For the new build, its identity is compared with the
/// checked one immediately before `execve`. Returns only on failure, after
/// undoing the state and the flags.
fn exec_with_listeners(
    pid_file: &Path,
    program: &Path,
    request_id: &str,
    kind: ExecKind<'_>,
    listeners: &[(ListenerKey, OwnedFd)],
) -> ExecFailure {
    let (fallback, restart, stands_in_for) = match kind {
        ExecKind::Target(..) => (false, false, None),
        ExecKind::Fallback(target) => (true, false, Some(target.to_path_buf())),
        ExecKind::Restart(target) => (false, true, Some(target.to_path_buf())),
    };
    let state = ExecState {
        requested_at_ms: now_ms(),
        pid: std::process::id(),
        request_id: request_id.to_string(),
        fallback,
        restart,
        program: stands_in_for,
        listeners: passed_listeners(listeners),
    };
    if let Err(error) = write_state(pid_file, &state) {
        return ExecFailure::Failed(error);
    }
    let keep: Vec<RawFd> = listeners.iter().map(|(_, fd)| fd.as_raw_fd()).collect();
    set_close_on_exec_except(&[], &keep);
    let argv = argv_for(program);
    let mut env = exec_environment(program, false);
    if let ExecKind::Target(_, runtime) = kind {
        let published = runtime.environment();
        env.retain(|(key, _)| !published.iter().any(|(name, _)| name == key));
        env.extend(published);
    }
    let failure = match kind {
        ExecKind::Target(checked, _) => {
            wait_while_test_hold_file_exists();
            // The last moment before the exec: the file at the path must
            // still be the one that ran when it was checked. (macOS has no
            // `fexecve`, so the path is what is exec'd; a change in the
            // instant between this check and `execve` is caught by the
            // fallback, as any failed start is.)
            match BuildRecord::of_target(program) {
                Ok(now) if now == *checked => {
                    if std::env::var_os(TEST_EXECVE_FAILS_ENV).is_some() {
                        ExecFailure::Failed(io::Error::from_raw_os_error(libc::ENOEXEC))
                    } else {
                        ExecFailure::Failed(execve(program, &argv, &env))
                    }
                }
                Ok(now) => ExecFailure::Changed(format!(
                    "the target {} changed between its check and the exec (checked {checked:?}, \
                     now {now:?})",
                    program.display()
                )),
                Err(error) => ExecFailure::Changed(format!(
                    "the target {} changed between its check and the exec: {error}",
                    program.display()
                )),
            }
        }
        ExecKind::Fallback(_) | ExecKind::Restart(_) => {
            ExecFailure::Failed(execve(program, &argv, &env))
        }
    };
    // Still this image: undo, so a later attempt starts clean.
    for fd in &keep {
        set_cloexec(*fd, true);
    }
    let _ = std::fs::remove_file(exec_state_path(pid_file));
    failure
}

/// This process's arguments with `program` as `argv[0]`.
fn argv_for(program: &Path) -> Vec<OsString> {
    let mut argv: Vec<OsString> = std::env::args_os().collect();
    if argv.is_empty() {
        argv.push(program.as_os_str().to_os_string());
    } else {
        argv[0] = program.as_os_str().to_os_string();
    }
    argv
}

/// This process's environment without what the exec must not carry
/// ([`ENV_NOT_CARRIED`]; the readiness token stays when `same_start`, an exec
/// that is still the start its spawner waits for), with `AH_BIN` (the
/// executable the daemon identifies itself by, and the one the sessions it
/// starts run) naming the program exec'd when it was set. A preserved copy
/// exec'd this way stays on disk while an image runs from it.
fn exec_environment(program: &Path, same_start: bool) -> Vec<(OsString, OsString)> {
    std::env::vars_os()
        .filter(|(key, _)| {
            !ENV_NOT_CARRIED
                .iter()
                .any(|name| key == name && !(same_start && *name == crate::client::READY_TOKEN_ENV))
        })
        .map(|(key, value)| {
            if key == "AH_BIN" {
                (key, program.as_os_str().to_os_string())
            } else {
                (key, value)
            }
        })
        .collect()
}

/// The marker the image writes when it enters the hold of
/// [`TEST_HOLD_FILE_ENV`] (`<hold>.entered`), so a test acts only once the
/// image waits there.
pub fn test_hold_entered_path(hold: &Path) -> PathBuf {
    let mut name = hold.as_os_str().to_os_string();
    name.push(".entered");
    PathBuf::from(name)
}

fn wait_while_test_hold_file_exists() {
    let Some(hold) = std::env::var_os(TEST_HOLD_FILE_ENV) else {
        return;
    };
    let hold = PathBuf::from(hold);
    if hold.exists() {
        // Tell the test the image is inside the hold: anything it changes now
        // happens between the check of the target and the exec.
        let _ = std::fs::write(test_hold_entered_path(&hold), b"");
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while hold.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Create the owner-only [`previous_build_dir`] if needed and check it: a
/// directory itself (not a link to one), owned by this user, with no access
/// for anyone else.
fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    check_private_dir(dir)
}

/// Check that `dir` is a directory itself (not a link), owned by the
/// effective user, with no access for group or others.
fn check_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = std::fs::symlink_metadata(dir)?;
    // SAFETY: geteuid cannot fail.
    let euid = unsafe { libc::geteuid() };
    if !metadata.file_type().is_dir() || metadata.uid() != euid || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "{} is not a private directory of this user (a directory, not a link, mode 0700)",
            dir.display()
        )));
    }
    Ok(())
}

/// Remove the preserved builds in [`previous_build_dir`] except `keep`; the
/// directory goes too when nothing is kept. A link in the directory's place
/// is removed, never followed.
///
/// # Errors
/// Something that was to go could not be removed.
fn remove_preserved_builds_except(pid_file: &Path, keep: Option<&Path>) -> io::Result<()> {
    let dir = previous_build_dir(pid_file);
    let Ok(metadata) = std::fs::symlink_metadata(&dir) else {
        return Ok(());
    };
    if !metadata.file_type().is_dir() {
        return std::fs::remove_file(&dir);
    }
    let keep = keep.filter(|keep| keep.parent() == Some(dir.as_path()));
    let Some(keep) = keep else {
        return std::fs::remove_dir_all(&dir);
    };
    let mut result = Ok(());
    for entry in std::fs::read_dir(&dir)?.flatten() {
        let path = entry.path();
        if path != keep {
            if let Err(error) = std::fs::remove_file(&path) {
                result = Err(error);
            }
        }
    }
    result
}

/// Copy this image's executable (`own`, opened at startup, so the build that
/// runs even after its path was updated in place) into the private
/// [`previous_build_dir`], removing earlier copies but the one this image
/// runs from (it stays on disk while it runs). On APFS the copy is a clone
/// (`fclonefileat(2)`), which costs no space.
fn preserve_previous_build(pid_file: &Path, own: &std::fs::File) -> io::Result<BuildRecord> {
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    let dir = previous_build_dir(pid_file);
    let running = state().own_executable_path.clone();
    let _ = remove_preserved_builds_except(pid_file, running.as_deref());
    ensure_private_dir(&dir)?;
    let destination = dir.join(format!("ah-{}-{}", std::process::id(), now_ms()));
    let cloned = clone_file(own, &destination);
    if !cloned {
        let mut source = own.try_clone()?;
        use std::io::Seek as _;
        source.seek(io::SeekFrom::Start(0))?;
        let mut target = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&destination)?;
        io::copy(&mut source, &mut target)?;
        target.sync_all()?;
    }
    std::fs::set_permissions(&destination, std::fs::Permissions::from_mode(0o700))?;
    let record = BuildRecord::of(&destination)?;
    let expected = own.metadata()?.len();
    if record.len != expected {
        return Err(io::Error::other(format!(
            "the copy of the running build has {} bytes, not {expected}",
            record.len
        )));
    }
    Ok(record)
}

#[cfg(target_os = "macos")]
fn clone_file(own: &std::fs::File, destination: &Path) -> bool {
    let Ok(destination) = CString::new(destination.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: a valid descriptor and a NUL-terminated path; `fclonefileat`
    // creates `destination` (it must not exist) as a clone of the file.
    unsafe { libc::fclonefileat(own.as_raw_fd(), libc::AT_FDCWD, destination.as_ptr(), 0) == 0 }
}

#[cfg(not(target_os = "macos"))]
fn clone_file(_own: &std::fs::File, _destination: &Path) -> bool {
    false
}

// ---------------------------------------------------------------------------
// Descriptors
// ---------------------------------------------------------------------------

/// The descriptors open in this process now (`/dev/fd`, which on Linux is
/// `/proc/self/fd`), without the one the listing itself used.
pub fn open_descriptors() -> Vec<RawFd> {
    let listed: Vec<RawFd> = match std::fs::read_dir("/dev/fd") {
        Ok(entries) => entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_str().and_then(|n| n.parse().ok()))
            .collect(),
        Err(_) => Vec::new(),
    };
    // The directory's own descriptor is closed now: F_GETFD fails on it.
    let mut open: Vec<RawFd> = listed
        .into_iter()
        // SAFETY: F_GETFD only reads the descriptor flags.
        .filter(|fd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } != -1)
        .collect();
    open.sort_unstable();
    open.dedup();
    open
}

fn set_cloexec(fd: RawFd, on: bool) -> bool {
    // SAFETY: F_GETFD/F_SETFD only touch the descriptor flags of `fd`.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags == -1 {
            return false;
        }
        let wanted = if on {
            flags | libc::FD_CLOEXEC
        } else {
            flags & !libc::FD_CLOEXEC
        };
        wanted == flags || libc::fcntl(fd, libc::F_SETFD, wanted) != -1
    }
}

/// Make every open descriptor above stdio close-on-exec, except those in
/// `untouched`; clear the flag on those in `inheritable`.
fn set_close_on_exec_except(untouched: &[RawFd], inheritable: &[RawFd]) {
    for fd in open_descriptors() {
        if fd <= 2 || untouched.contains(&fd) {
            continue;
        }
        set_cloexec(fd, !inheritable.contains(&fd));
    }
    for fd in inheritable {
        set_cloexec(*fd, false);
    }
}

fn dup_cloexec(fd: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: F_DUPFD_CLOEXEC returns a new descriptor this function owns.
    let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if dup == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `dup` was just created and is owned by nothing else.
    Ok(unsafe { OwnedFd::from_raw_fd(dup) })
}

/// Check that `fd` is a listening socket, make it close-on-exec, and own it.
fn adopt_descriptor(fd: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: fstat writes into the zeroed struct only.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut stat) } == -1 {
        return Err(io::Error::last_os_error());
    }
    if stat.st_mode & libc::S_IFMT != libc::S_IFSOCK {
        return Err(io::Error::other("not a socket"));
    }
    if !is_listening_socket(fd)? {
        return Err(io::Error::other("not listening"));
    }
    set_cloexec(fd, true);
    // SAFETY: the exec passed `fd` to this image to own; nothing else in it
    // knows the number.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Whether `a` and `b` refer to the same socket (device and inode of
/// `fstat(2)`, which sockets have on Linux and macOS).
fn same_open_socket(a: RawFd, b: RawFd) -> bool {
    let identity = |fd: RawFd| {
        // SAFETY: fstat writes into the zeroed struct only.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        (unsafe { libc::fstat(fd, &mut stat) } == 0
            && stat.st_mode & libc::S_IFMT == libc::S_IFSOCK)
            .then_some((stat.st_dev, stat.st_ino))
    };
    matches!((identity(a), identity(b)), (Some(x), Some(y)) if x == y)
}

/// Whether the socket `fd` is listening: `SO_ACCEPTCONN` where the system
/// answers it for the socket's family (Linux does for every family). macOS
/// answers it with `ENOPROTOOPT` for some sockets (Unix-domain ones among
/// them); there a stream socket with no peer (`getpeername(2)` fails with
/// `ENOTCONN`) is taken as listening, which for a descriptor the exec named a
/// listener tells a listening socket from a connected one.
fn is_listening_socket(fd: RawFd) -> io::Result<bool> {
    let int_option = |option: libc::c_int| -> io::Result<libc::c_int> {
        let mut value: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: the option writes one int into `value`.
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                option,
                (&mut value as *mut libc::c_int).cast(),
                &mut len,
            )
        };
        if rc == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(value)
        }
    };
    match int_option(libc::SO_ACCEPTCONN) {
        Ok(accepting) => return Ok(accepting != 0),
        Err(error) if error.raw_os_error() == Some(libc::ENOPROTOOPT) => {}
        Err(error) => return Err(error),
    }
    if int_option(libc::SO_TYPE)? != libc::SOCK_STREAM {
        return Ok(false);
    }
    // SAFETY: getpeername writes at most `len` bytes into the zeroed storage.
    let mut address: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    let rc = unsafe {
        libc::getpeername(
            fd,
            (&mut address as *mut libc::sockaddr_storage).cast(),
            &mut len,
        )
    };
    if rc == 0 {
        return Ok(false);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ENOTCONN) {
        Ok(true)
    } else {
        Err(error)
    }
}

fn execve(program: &Path, argv: &[OsString], env: &[(OsString, OsString)]) -> io::Error {
    let Ok(c_program) = CString::new(program.as_os_str().as_bytes()) else {
        return io::Error::other("the program path contains a NUL byte");
    };
    let c_argv: Vec<CString> =
        argv.iter().filter_map(|arg| CString::new(arg.as_bytes()).ok()).collect();
    let c_env: Vec<CString> = env
        .iter()
        .filter_map(|(key, value)| {
            let mut entry = key.as_bytes().to_vec();
            entry.push(b'=');
            entry.extend_from_slice(value.as_bytes());
            CString::new(entry).ok()
        })
        .collect();
    let mut argv_ptrs: Vec<*const libc::c_char> = c_argv.iter().map(|a| a.as_ptr()).collect();
    argv_ptrs.push(std::ptr::null());
    let mut env_ptrs: Vec<*const libc::c_char> = c_env.iter().map(|e| e.as_ptr()).collect();
    env_ptrs.push(std::ptr::null());
    // SAFETY: NUL-terminated strings and NULL-terminated pointer arrays that
    // outlive the call; execve returns only on failure.
    unsafe {
        libc::execve(c_program.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr());
    }
    io::Error::last_os_error()
}

// ---------------------------------------------------------------------------
// The coordinator's side
// ---------------------------------------------------------------------------

/// How an in-place hand-over ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InPlaceOutcome {
    /// The new build serves under the same pid.
    Serving,
    /// The new build failed and the previous build serves again (`pid`).
    FellBack { reason: String, pid: u32 },
    /// The daemon did not take the request within the budget: a daemon of a
    /// build that predates the in-place hand-over ignores it (`SIGWINCH`'s
    /// default disposition). The caller decides what to do with it
    /// ([`stop_daemon_that_ignored_the_request`]).
    NotTaken,
}

/// Budgets of [`hand_over_in_place`].
#[derive(Debug, Clone, Copy)]
pub struct InPlaceBudgets {
    /// For the daemon to take the request (accept or refuse it).
    pub take: Duration,
    /// For the whole hand-over.
    pub total: Duration,
}

/// Ask the daemon `daemon_pid` of `pid_file` to exec `target` in place, and
/// wait for the outcome. Starts nothing: the daemon execs itself.
///
/// # Errors
/// The target is the build the daemon already fell back from
/// ([`known_bad_refusal`]), the daemon refused (the message is its reason),
/// did not take the request (an older build), did not exec because the
/// target changed after its check ([`ExecStage::Aborted`]; it serves on), or
/// the hand-over did not end within the budget.
pub fn hand_over_in_place(
    pid_file: &Path,
    daemon_pid: u32,
    target: &Path,
    budgets: InPlaceBudgets,
) -> Result<InPlaceOutcome> {
    hand_over_in_place_with(
        pid_file,
        daemon_pid,
        target,
        &ExecRuntime::default(),
        budgets,
    )
}

/// [`hand_over_in_place`], with the values the new image runs with
/// ([`ExecRuntime`]): the activation's installed-version directory and store.
///
/// # Errors
/// As [`hand_over_in_place`].
pub fn hand_over_in_place_with(
    pid_file: &Path,
    daemon_pid: u32,
    target: &Path,
    runtime: &ExecRuntime,
    budgets: InPlaceBudgets,
) -> Result<InPlaceOutcome> {
    if let Some(refusal) = known_bad_refusal(pid_file, target) {
        bail!("{refusal}");
    }
    let request = write_exec_request_with(pid_file, daemon_pid, target, runtime)?;
    // SAFETY: kill(2) with a pid and a signal number.
    if unsafe { libc::kill(daemon_pid as libc::pid_t, EXEC_REQUEST_SIGNAL) } == -1 {
        let error = io::Error::last_os_error();
        let _ = std::fs::remove_file(exec_request_path(pid_file));
        bail!("could not signal the daemon (pid {daemon_pid}) to hand over in place: {error}");
    }
    let started = std::time::Instant::now();
    loop {
        let record = read_exec_record(pid_file).filter(|r| r.request_id == request.request_id);
        match record.as_ref().map(|r| &r.stage) {
            Some(ExecStage::Refused { reason }) => {
                bail!("the daemon (pid {daemon_pid}) refused the in-place hand-over: {reason}")
            }
            Some(ExecStage::Aborted { reason }) => {
                bail!(
                    "the daemon (pid {daemon_pid}) did not hand over in place: {reason}; it \
                     restarted its own build in place and serves on. Check what replaced the \
                     target, then rerun the activation"
                )
            }
            Some(ExecStage::Serving) => {
                let serving = crate::pidfile::read_pid_file_opt(pid_file).ok().flatten();
                if serving.is_some_and(|pf| pf.pid == daemon_pid) {
                    return Ok(InPlaceOutcome::Serving);
                }
            }
            Some(ExecStage::FallbackServing { reason }) => {
                return Ok(InPlaceOutcome::FellBack {
                    reason: reason.clone(),
                    pid: record.as_ref().map_or(daemon_pid, |r| r.pid),
                });
            }
            Some(_) => {}
            None if started.elapsed() >= budgets.take => {
                let _ = std::fs::remove_file(exec_request_path(pid_file));
                return Ok(InPlaceOutcome::NotTaken);
            }
            None => {}
        }
        if started.elapsed() >= budgets.total {
            bail!(
                "the in-place hand-over of the daemon (pid {daemon_pid}) did not finish within \
                 {:?}; its record {} says {:?}",
                budgets.total,
                exec_record_path(pid_file).display(),
                record.map(|r| r.stage)
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What an activation says when a daemon `daemon_pid` did not take the
/// in-place hand-over request and is not stopped (`reason` says why): the
/// operator action, a command that exists (`ah` has none to stop a daemon).
pub fn not_taken_message(daemon_pid: u32, reason: &str) -> String {
    format!(
        "the daemon (pid {daemon_pid}) did not take the in-place hand-over request; a daemon of \
         a build that predates the in-place hand-over ignores it. {reason}. Stop it with its \
         clean stop, `kill -TERM {daemon_pid}` (it finishes its shutdown and its sessions' \
         recorders reconnect to the next daemon), then rerun the activation"
    )
}

/// Stop the daemon `daemon_pid` of `pid_file`, which did not take the
/// in-place hand-over request, so the activation can start `target_version`
/// in its place (`specs/Daemon-Hot-Upgrades.md` § In-place hand-over (macOS),
/// step 2).
///
/// Only a daemon proven to be this user's Agent Harbor daemon of an older
/// build is stopped (operator decision of 2026-12-09): `pid_file` is this
/// user's and still names `daemon_pid`, a daemon holds its instance lock, the
/// process is alive and this user's, and the version the PID file advertises
/// is not `target_version`'s. It is sent `SIGTERM`, its clean stop, and given
/// `wait` to exit and release the lock. Nothing is ever sent `SIGKILL`.
///
/// # Errors
/// [`not_taken_message`], with why: what could not be proven, or a daemon
/// still running after the wait. Nothing was stopped by force.
pub fn stop_daemon_that_ignored_the_request(
    pid_file: &Path,
    daemon_pid: u32,
    target_version: &str,
    wait: Duration,
) -> Result<()> {
    let refuse = |why: String| anyhow::anyhow!("{}", not_taken_message(daemon_pid, &why));
    let record = crate::pidfile::read_pid_file_opt(pid_file)
        .ok()
        .flatten()
        .ok_or_else(|| refuse("Its PID file is gone, so it was not stopped".to_string()))?;
    if record.pid != daemon_pid {
        return Err(refuse(format!(
            "Its PID file names pid {} now, so it was not stopped",
            record.pid
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        let owner = std::fs::metadata(pid_file).map(|meta| meta.uid()).ok();
        if owner != Some(me) {
            return Err(refuse(
                "Its PID file is not this user's, so it was not stopped".to_string(),
            ));
        }
    }
    if !crate::pidfile::daemon_instance_running(pid_file) {
        return Err(refuse(
            "No daemon holds its instance lock, so it is not proven to be this PID file's \
             daemon and was not stopped"
                .to_string(),
        ));
    }
    let build = |version: &str| version.split('|').next().unwrap_or(version).to_string();
    if build(&record.version) == build(target_version) {
        return Err(refuse(format!(
            "It already advertises the target build ({}), so it was not stopped",
            build(&record.version)
        )));
    }
    // SAFETY: kill(2) with a pid and signal 0 probes; it sends nothing.
    if unsafe { libc::kill(daemon_pid as libc::pid_t, 0) } != 0 {
        return Err(refuse(
            "The process is gone or not this user's, so it was not stopped".to_string(),
        ));
    }
    // SAFETY: kill(2) with a pid and a signal number.
    if unsafe { libc::kill(daemon_pid as libc::pid_t, libc::SIGTERM) } != 0 {
        let error = std::io::Error::last_os_error();
        return Err(refuse(format!("SIGTERM could not be sent ({error})")));
    }
    let started = std::time::Instant::now();
    loop {
        let running =
            crate::pidfile::is_pid_alive(daemon_pid) && !crate::pidfile::is_zombie(daemon_pid);
        if !running && !crate::pidfile::daemon_instance_running(pid_file) {
            return Ok(());
        }
        if started.elapsed() >= wait {
            return Err(refuse(format!(
                "It was sent SIGTERM and was still running after {wait:?}"
            )));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd as _;

    fn pid_file_in(dir: &Path) -> PathBuf {
        dir.join("server.pid")
    }

    /// The request is honoured once, only while fresh, only by the daemon it
    /// names, and only as this user's private regular file.
    #[test]
    fn an_exec_request_is_private_fresh_and_consumed_once() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        let own = std::process::id();
        let path = exec_request_path(&pid_file);
        assert_eq!(path, dir.path().join("server.pid.exec-request"));

        let written = write_exec_request(&pid_file, own, Path::new("/x/ah")).expect("write");
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");
        assert_eq!(take_exec_request(&pid_file), Some(written));
        assert!(take_exec_request(&pid_file).is_none(), "consumed once");

        // Another daemon's request.
        write_exec_request(&pid_file, own.wrapping_add(1), Path::new("/x/ah")).expect("write");
        assert!(
            take_exec_request(&pid_file).is_none(),
            "another pid's request"
        );

        // Stale.
        let stale = ExecRequest {
            request_id: "stale".into(),
            requested_at_ms: now_ms() - REQUEST_FRESH_FOR.as_millis() as i64 - 1_000,
            daemon_pid: own,
            target: "/x/ah".into(),
            runtime: ExecRuntime::default(),
        };
        write_private_file(&path, &serde_json::to_vec(&stale).unwrap(), false).unwrap();
        assert!(take_exec_request(&pid_file).is_none(), "a stale request");
        assert!(!path.exists(), "a stale request is removed");

        // Loose mode.
        write_exec_request(&pid_file, own, Path::new("/x/ah")).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            take_exec_request(&pid_file).is_none(),
            "a world-readable request"
        );

        // A symlink planted in its place.
        let elsewhere = dir.path().join("planted");
        let fresh = ExecRequest {
            request_id: "planted".into(),
            requested_at_ms: now_ms(),
            daemon_pid: own,
            target: "/x/ah".into(),
            runtime: ExecRuntime::default(),
        };
        write_private_file(&elsewhere, &serde_json::to_vec(&fresh).unwrap(), false).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        assert!(
            take_exec_request(&pid_file).is_none(),
            "a symlinked request"
        );
        assert!(elsewhere.exists(), "the link's target is left alone");

        // Owned by another user.
        write_exec_request(&pid_file, own, Path::new("/x/ah")).expect("write");
        // SAFETY: geteuid cannot fail.
        let other = unsafe { libc::geteuid() }.wrapping_add(1);
        let taken: Option<ExecRequest> = crate::private_request::take_fresh_request_owned_by(
            &path,
            Some(other),
            REQUEST_FRESH_FOR,
            |r: &ExecRequest| r.requested_at_ms,
            "test",
        );
        assert!(taken.is_none(), "a request owned by another user");
    }

    /// The state an exec leaves is read by the same pid only, once, while
    /// fresh, and never through a link.
    #[test]
    fn the_exec_state_is_read_by_the_same_pid_once_while_fresh() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        let path = exec_state_path(&pid_file);
        let state = |pid: u32, at: i64| ExecState {
            requested_at_ms: at,
            pid,
            request_id: "r".into(),
            fallback: false,
            restart: false,
            program: None,
            listeners: vec![PassedListener {
                role: ListenerRole::Control,
                fd: 9,
                path: None,
            }],
        };
        write_state(&pid_file, &state(std::process::id(), now_ms())).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let taken = take_state(&pid_file).expect("a fresh state for this pid");
        assert_eq!(taken.listeners, state(0, 0).listeners);
        assert!(take_state(&pid_file).is_none(), "consumed once");
        // The first take above consumed it.
        assert!(!path.exists());

        write_state(
            &pid_file,
            &state(std::process::id().wrapping_add(1), now_ms()),
        )
        .unwrap();
        assert!(take_state(&pid_file).is_none(), "another pid's state");
        write_state(
            &pid_file,
            &state(
                std::process::id(),
                now_ms() - STATE_FRESH_FOR.as_millis() as i64 - 1_000,
            ),
        )
        .unwrap();
        assert!(take_state(&pid_file).is_none(), "a stale state");
    }

    /// The macOS target rule: only an app bundle's daemon binary, never one
    /// in the activation store or the Nix store; the message names the
    /// operator's action.
    #[test]
    fn only_an_app_bundle_daemon_binary_is_exec_in_place_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = dir.path().join("activation-store");
        let bundle = dir.path().join("Agent Harbor.app/Contents/Resources/cli/ah");
        assert!(is_bundle_daemon_binary(&bundle));
        assert_eq!(bundle_exec_target_refusal(&bundle, Some(&store)), None);
        for (target, what) in [
            (store.join("versions/v2/bin/ah"), "activation store"),
            (
                PathBuf::from("/nix/store/abc-agent-harbor/bin/ah"),
                "Nix store",
            ),
            (
                dir.path().join("bin/ah"),
                "not the daemon binary of an app bundle",
            ),
            (
                store.join("versions/v2/Agent Harbor.app/Contents/Resources/cli/ah"),
                "activation store",
            ),
        ] {
            let refusal = bundle_exec_target_refusal(&target, Some(&store))
                .unwrap_or_else(|| panic!("{} was accepted", target.display()));
            assert!(refusal.contains(what), "{refusal}");
            assert!(
                refusal.contains("install or update the signed Agent Harbor app bundle"),
                "{refusal}"
            );
            assert!(refusal.contains("then rerun"), "{refusal}");
        }
    }

    /// On macOS the daemon execs only an in-place update of its own bundle.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_macos_daemon_execs_only_its_own_bundle_binary() {
        let own = Path::new("/Applications/Agent Harbor.app/Contents/Resources/cli/ah");
        assert_eq!(daemon_exec_target_refusal(own, own), None);
        let other = Path::new("/Users/x/Other.app/Contents/Resources/cli/ah");
        assert!(daemon_exec_target_refusal(other, own).is_some());
        assert!(daemon_exec_target_refusal(Path::new("/tmp/ah"), own).is_some());
    }

    /// Never displace the bundle (operator decision of 2026-11-21): a daemon
    /// that runs an app bundle's daemon binary execs only an update of that
    /// bundle; a daemon of another build (a Mac without the app bundle) execs
    /// the coordinator's choice, a Nix-store build included.
    #[cfg(target_os = "macos")]
    #[test]
    fn only_a_bundle_daemon_refuses_a_non_bundle_target() {
        let bundle = Path::new("/Applications/Agent Harbor.app/Contents/Resources/cli/ah");
        let nix = Path::new("/nix/store/abc-agent-harbor/bin/ah");
        assert!(daemon_exec_target_refusal(nix, bundle).is_some());
        assert_eq!(daemon_exec_target_refusal(nix, nix), None);
        assert_eq!(
            daemon_exec_target_refusal(Path::new("/x/activation-store/v2/bin/ah"), nix),
            None
        );
    }

    /// The client rule of the same decision: a live daemon on an app bundle's
    /// daemon binary (also the retained copy standing in for one) is kept by
    /// a client of a non-bundle build, and only then.
    #[test]
    fn a_bundle_daemon_is_kept_against_a_non_bundle_client_and_only_then() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        let bundle = Path::new("/Applications/Agent Harbor.app/Contents/Resources/cli/ah");
        let nix = Path::new("/nix/store/abc-agent-harbor/bin/ah");
        let version =
            |path: &Path| format!("0.6.17|bin:{}:1:2:3:4:5|runtime-tools:q=/x", path.display());
        let kept = app_bundle_keep_reason(&pid_file, &version(bundle), Some(nix))
            .expect("the bundle daemon is kept");
        assert!(kept.contains("never replaces the bundle"), "{kept}");
        assert_eq!(
            app_bundle_keep_reason(&pid_file, &version(bundle), Some(bundle)),
            None,
            "a bundle client follows the usual rules"
        );
        assert_eq!(
            app_bundle_keep_reason(&pid_file, &version(nix), Some(nix)),
            None,
            "a non-bundle daemon follows the usual rules"
        );
        // The retained copy serving in place of a failed bundle build.
        let app = dir.path().join("App.app/Contents/Resources/cli/ah");
        std::fs::create_dir_all(app.parent().unwrap()).unwrap();
        let bad = build_file(&app, b"failed build");
        ensure_private_dir(&previous_build_dir(&pid_file)).unwrap();
        let retained = previous_build_dir(&pid_file).join("ah-1-2");
        let good = build_file(&retained, b"previous build");
        write_known_bad(
            &pid_file,
            &KnownBadBuild {
                bad,
                good,
                reason: "r".into(),
                request_id: "r".into(),
                recorded_at_ms: 0,
            },
        )
        .unwrap();
        assert_eq!(
            daemon_bundle_program(&pid_file, &version(&retained)).as_deref(),
            Some(app.as_path())
        );
        assert!(app_bundle_keep_reason(&pid_file, &version(&retained), Some(nix)).is_some());
    }

    /// The bundle redirect's decision: a non-bundle program goes to the
    /// installed bundle's daemon binary; a bundle program, no installed
    /// bundle, or an installed bundle that is the known-bad build, stays.
    #[test]
    fn the_bundle_redirect_goes_to_an_installed_bundle_only_when_it_may() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        let apps = dir.path().join("Applications");
        let bundle = apps
            .join(ah_core::resident::autostart::MACOS_APP_BUNDLE_NAME)
            .join(ah_core::resident::autostart::MACOS_APP_BUNDLE_DAEMON);
        let nix = Path::new("/nix/store/abc-agent-harbor/bin/ah");
        let dirs = vec![apps.clone()];
        assert_eq!(
            bundle_redirect_target(&pid_file, Some(nix), &dirs),
            None,
            "none installed"
        );
        std::fs::create_dir_all(bundle.parent().unwrap()).unwrap();
        let bad = build_file(&bundle, b"bundle build");
        assert_eq!(
            bundle_redirect_target(&pid_file, Some(nix), &dirs).as_deref(),
            Some(bundle.as_path())
        );
        assert_eq!(
            bundle_redirect_target(&pid_file, Some(&bundle), &dirs),
            None,
            "a bundle binary never redirects"
        );
        ensure_private_dir(&previous_build_dir(&pid_file)).unwrap();
        let retained = previous_build_dir(&pid_file).join("ah-1-2");
        let good = build_file(&retained, b"previous build");
        write_known_bad(
            &pid_file,
            &KnownBadBuild {
                bad,
                good,
                reason: "r".into(),
                request_id: "r".into(),
                recorded_at_ms: 0,
            },
        )
        .unwrap();
        assert_eq!(
            bundle_redirect_target(&pid_file, Some(nix), &dirs),
            None,
            "never to the known-bad build"
        );
    }

    /// The previous build a fallback exec'd that started without the exec
    /// state (stale by the time a slow first exec of the copy came up) but
    /// as the retained build standing in for the failed one records the
    /// fallback as serving, so the coordinator sees it.
    #[test]
    fn a_retained_build_started_without_the_exec_state_records_the_fallback_serving() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        ensure_private_dir(&previous_build_dir(&pid_file)).unwrap();
        let retained = previous_build_dir(&pid_file).join("ah-1-2");
        let previous = build_file(&retained, b"previous build");
        write_record(
            &pid_file,
            &ExecRecord {
                request_id: "r".into(),
                pid: std::process::id(),
                target: "/x/App.app/Contents/Resources/cli/ah".into(),
                target_identity: None,
                previous: Some(previous),
                stage: ExecStage::FallenBack {
                    reason: "it died".into(),
                },
                updated_at_ms: 0,
            },
        )
        .unwrap();
        {
            let mut st = state();
            st.pid_file = Some(pid_file.clone());
            st.mode = StartMode::Fresh;
            st.substitute = true;
            st.own_executable_path = Some(retained.clone());
        }
        mark_ready();
        assert_eq!(
            read_exec_record(&pid_file).map(|r| r.stage),
            Some(ExecStage::FallbackServing {
                reason: "it died".into()
            })
        );
        assert!(
            retained.exists(),
            "the retained build stays while it serves"
        );
    }

    /// The record round-trips with its stage, and a fallback happens only
    /// from `exec-pending`: once the record says `fallen-back`, nothing falls
    /// back again.
    #[test]
    fn a_record_falls_back_only_from_exec_pending() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        let previous_path = dir.path().join("previous");
        std::fs::write(&previous_path, b"#!/bin/sh\nexit 0\n").unwrap();
        let record = ExecRecord {
            request_id: "r".into(),
            pid: std::process::id(),
            target: "/x/ah".into(),
            target_identity: None,
            previous: Some(BuildRecord::of(&previous_path).unwrap()),
            stage: ExecStage::FallenBack { reason: "x".into() },
            updated_at_ms: 0,
        };
        write_record(&pid_file, &record).unwrap();
        let read = read_exec_record(&pid_file).expect("record");
        assert_eq!(read.stage, record.stage);
        // This test process is a fresh start: no fallback from here.
        let error = fall_back_now("test");
        assert!(error.to_string().contains("not the new build"), "{error}");
        // A changed preserved build is not exec'd.
        std::fs::write(&previous_path, b"changed").unwrap();
        let mut pending = record.clone();
        pending.stage = ExecStage::ExecPending;
        let refused = exec_previous(&pid_file, pending, "x", Vec::new());
        assert!(refused.to_string().contains("changed"), "{refused}");
        assert_eq!(
            read_exec_record(&pid_file).unwrap().stage,
            record.stage,
            "an unexec'd fallback leaves the record"
        );
    }

    /// A build file with known contents at `path`.
    fn build_file(path: &Path, body: &[u8]) -> BuildRecord {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        BuildRecord::of(path).unwrap()
    }

    fn payload_for(record: &BuildRecord, path: &Path) -> String {
        format!(
            "0.6.17|bin:{}:{}:{}:{}:{}:{}|runtime-tools:qemu=/x",
            path.display(),
            record.dev,
            record.ino,
            record.len,
            record.mtime,
            record.mtime_nsec
        )
    }

    /// A client whose own build is the known-bad one keeps the retained
    /// previous build serving in its place; a client of another build, or a
    /// daemon that is not the retained build, gets no such answer.
    #[test]
    fn a_client_of_the_known_bad_build_keeps_the_previous_build_serving_in_its_place() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        let bundle = dir.path().join("App.app/Contents/Resources/cli/ah");
        std::fs::create_dir_all(bundle.parent().unwrap()).unwrap();
        let bad = build_file(&bundle, b"new build");
        ensure_private_dir(&previous_build_dir(&pid_file)).unwrap();
        let retained = previous_build_dir(&pid_file).join("ah-1-2");
        let good = build_file(&retained, b"previous build");
        let client = payload_for(&bad, &bundle);
        let daemon = payload_for(&good, &retained);
        assert_eq!(
            serves_in_place_of_known_bad(&pid_file, &daemon, &client),
            None,
            "no record, no keep"
        );
        write_known_bad(
            &pid_file,
            &KnownBadBuild {
                bad: bad.clone(),
                good: good.clone(),
                reason: "it hung".into(),
                request_id: "r".into(),
                recorded_at_ms: now_ms(),
            },
        )
        .unwrap();
        let note = serves_in_place_of_known_bad(&pid_file, &daemon, &client)
            .expect("the substitute is kept");
        assert!(note.contains("it hung"), "{note}");
        // A client of another build at the same path.
        let other = build_file(&dir.path().join("other"), b"another build");
        assert_eq!(
            serves_in_place_of_known_bad(&pid_file, &daemon, &payload_for(&other, &bundle)),
            None
        );
        // A daemon that is not the retained build.
        assert_eq!(
            serves_in_place_of_known_bad(&pid_file, &payload_for(&other, &bundle), &client),
            None
        );
        // The coordinator and the daemon refuse the known-bad file, and only it.
        let refusal = known_bad_refusal(&pid_file, &bundle).expect("refused");
        assert!(refusal.contains("already failed"), "{refusal}");
        assert!(refusal.contains("install a different build"), "{refusal}");
        let staging = dir.path().join("staging");
        build_file(&staging, b"a newer build");
        std::fs::rename(&staging, &bundle).unwrap();
        assert_eq!(known_bad_refusal(&pid_file, &bundle), None);
    }

    /// The payload identity's numeric file fields are read back exactly.
    #[test]
    fn the_file_identity_of_a_payload_version_is_read_back() {
        assert_eq!(
            payload_binary_identity("0.6.17|bin:/a:b/App.app/ah:1:2:3:4:5|runtime-tools:q=/x"),
            Some((1, 2, 3, 4, 5))
        );
        assert_eq!(payload_binary_identity("0.6.17"), None);
        assert_eq!(payload_binary_identity("0.6.17|bin::1:2:3:4:5"), None);
    }

    /// The retained build's directory counts only as a private directory of
    /// this user: not through a link, not with access for others.
    #[test]
    fn the_retained_build_directory_must_be_private_and_not_a_link() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let private = dir.path().join("private");
        ensure_private_dir(&private).expect("created private");
        check_private_dir(&private).expect("private");
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(check_private_dir(&private).is_err(), "a loose mode");
        let link = dir.path().join("link");
        let elsewhere = dir.path().join("elsewhere");
        ensure_private_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        assert!(ensure_private_dir(&link).is_err(), "a link is not followed");
        // Clearing removes a link in the directory's place, not its target.
        let pid_file = pid_file_in(dir.path());
        std::os::unix::fs::symlink(&elsewhere, previous_build_dir(&pid_file)).unwrap();
        std::fs::write(elsewhere.join("keep-me"), b"x").unwrap();
        let _ = clear_known_bad(&pid_file, None);
        assert!(previous_build_dir(&pid_file).symlink_metadata().is_err());
        assert!(elsewhere.join("keep-me").exists());
    }

    /// A start beside an obsolete known-bad record (another build was
    /// installed at the failed build's path) clears it and the retained
    /// copies; a start of the retained build itself stands in for the failed
    /// build's program and keeps both.
    #[test]
    fn a_start_clears_an_obsolete_known_bad_record_and_the_retained_build_keeps_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        let bundle = dir.path().join("App.app/Contents/Resources/cli/ah");
        std::fs::create_dir_all(bundle.parent().unwrap()).unwrap();
        let bad = build_file(&bundle, b"new build");
        ensure_private_dir(&previous_build_dir(&pid_file)).unwrap();
        let retained = previous_build_dir(&pid_file).join("ah-1-2");
        let good = build_file(&retained, b"previous build");
        let known_bad = KnownBadBuild {
            bad,
            good: good.clone(),
            reason: "it hung".into(),
            request_id: "r".into(),
            recorded_at_ms: now_ms(),
        };
        write_known_bad(&pid_file, &known_bad).unwrap();
        // The retained build starting.
        let notes = start_beside_known_bad(&pid_file, &good);
        assert!(
            notes.iter().any(|n| n.contains("retained previous build")),
            "{notes:?}"
        );
        assert!(state().substitute);
        assert_eq!(state().program_path.as_deref(), Some(bundle.as_path()));
        assert!(read_known_bad(&pid_file).is_some() && retained.exists());
        // Another image, while the bundle still holds the failed build.
        let unrelated = build_file(&dir.path().join("unrelated"), b"unrelated");
        start_beside_known_bad(&pid_file, &unrelated);
        assert!(
            read_known_bad(&pid_file).is_some(),
            "still the failed build there"
        );
        // A new build is installed at the bundle path.
        let staging = dir.path().join("staging");
        build_file(&staging, b"a newer build");
        std::fs::rename(&staging, &bundle).unwrap();
        let notes = start_beside_known_bad(&pid_file, &unrelated);
        assert!(notes.iter().any(|n| n.contains("cleared")), "{notes:?}");
        assert!(read_known_bad(&pid_file).is_none());
        assert!(!previous_build_dir(&pid_file).exists());
    }

    /// The listener state these tests use is process-wide: one test at a
    /// time, each from an empty state.
    fn listener_state_for_test() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        let guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut st = state();
        st.registered.clear();
        st.serving.clear();
        st.adopted.clear();
        guard
    }

    /// A daemon that stops without an in-place exec frees its REST port when
    /// it stops serving it, not when the process exits: a hand-over's
    /// successor binds that port as soon as the PID file and the instance
    /// lock are released, and the duplicate kept for an exec held it
    /// listening until the end of the runtime's teardown (issue
    /// `2026-12-06-a-hand-overs-successor-exits-1-after-commit-and-leaves-no-trace-of-why`).
    #[test]
    fn releasing_the_listeners_frees_a_port_whose_server_stopped() {
        let _state = listener_state_for_test();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        register_listener(ListenerRole::Rest, listener.as_fd()).expect("register");
        // The server stops: its own listener is closed.
        drop(listener);
        let held = std::net::TcpListener::bind(addr);
        assert_eq!(
            held.as_ref().err().map(io::Error::kind),
            Some(io::ErrorKind::AddrInUse),
            "the duplicate kept for an exec still listens: {held:?}"
        );
        release_listeners();
        std::net::TcpListener::bind(addr)
            .expect("the port is free once the duplicates are released");
        assert!(state().registered.is_empty() && state().serving.is_empty());
    }

    /// The two task-manager sockets of an `AH_HOME` daemon
    /// (`specs/Auto-Daemonization.md` AD-AREQ10), bound under a short private
    /// directory: the transition path and `run/`.
    fn two_task_manager_sockets() -> (
        tempfile::TempDir,
        (PathBuf, std::os::unix::net::UnixListener),
        (PathBuf, std::os::unix::net::UnixListener),
    ) {
        let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
        let legacy = dir.path().join("task-manager.sock");
        let run = dir.path().join("run").join("task-manager.sock");
        std::fs::create_dir_all(run.parent().unwrap()).unwrap();
        let legacy_listener = std::os::unix::net::UnixListener::bind(&legacy).unwrap();
        let run_listener = std::os::unix::net::UnixListener::bind(&run).unwrap();
        (dir, (legacy, legacy_listener), (run, run_listener))
    }

    /// AD-AREQ10: two listeners of one role, bound at different paths, are both
    /// kept (keyed by role and bound path), in the order registered; a second
    /// registration of one replaces it in place. Before the exec both stop
    /// accepting (the descriptor each accept loop serves is detached) while
    /// both still listen through the kept duplicates, so a connection made
    /// then waits for the next image instead of being accepted and cut by the
    /// exec. With the registration keyed by role alone, the first socket was
    /// dropped from both lists: never passed, and never quiesced.
    #[test]
    fn two_task_manager_sockets_are_both_kept_and_both_stop_accepting() {
        let _state = listener_state_for_test();
        let (_dir, (legacy, legacy_listener), (run, run_listener)) = two_task_manager_sockets();
        register_listener(ListenerRole::TaskManager, legacy_listener.as_fd()).unwrap();
        register_listener(ListenerRole::TaskManager, run_listener.as_fd()).unwrap();
        register_listener(ListenerRole::TaskManager, legacy_listener.as_fd()).unwrap();
        let expected = vec![
            (ListenerRole::TaskManager, Some(legacy.clone())),
            (ListenerRole::TaskManager, Some(run.clone())),
        ];
        assert_eq!(registered_listeners(), expected, "both kept, in order");
        assert_eq!(
            state().serving.iter().map(|(key, _)| key.clone()).collect::<Vec<_>>(),
            expected,
            "both are served"
        );

        stop_accepting();
        for (path, listener) in [(&legacy, &legacy_listener), (&run, &run_listener)] {
            let served =
                listener.local_addr().ok().and_then(|a| a.as_pathname().map(Path::to_path_buf));
            assert_eq!(
                served,
                None,
                "the accept loop's descriptor of {} no longer refers to the socket",
                path.display()
            );
            std::os::unix::net::UnixStream::connect(path).unwrap_or_else(|error| {
                panic!(
                    "{} still listens for the next image: {error}",
                    path.display()
                )
            });
        }
        assert_eq!(registered_listeners(), expected, "both still passed");
    }

    /// AD-AREQ10: a passed listener is adopted only at the path it is bound to,
    /// as the socket itself says. The transition-path socket an image that
    /// predates `run/` passes is never taken as the `run/` socket (which is
    /// then bound afresh), and is taken at its own path.
    #[test]
    fn a_passed_listener_bound_elsewhere_is_not_adopted() {
        let _state = listener_state_for_test();
        let (_dir, (legacy, legacy_listener), (run, _run_listener)) = two_task_manager_sockets();
        let passed_fd = {
            use std::os::fd::IntoRawFd as _;
            dup_cloexec(legacy_listener.as_raw_fd()).unwrap().into_raw_fd()
        };
        // As an image that predates `path` passes it: no path named.
        let passed = PassedListener {
            role: ListenerRole::TaskManager,
            fd: passed_fd,
            path: None,
        };
        let mut notes = Vec::new();
        let adopted = adopt_passed(&mut state(), &passed, &mut notes).expect("a listening socket");
        assert_eq!(
            adopted.path.as_deref(),
            Some(legacy.as_path()),
            "keyed where it is bound"
        );
        assert!(adopted_listener_at(ListenerRole::TaskManager, &legacy));
        assert!(!adopted_listener_at(ListenerRole::TaskManager, &run));
        assert!(
            take_listener(ListenerRole::TaskManager, Some(&run)).is_none(),
            "never adopted as the run/ socket"
        );
        assert!(
            take_listener(ListenerRole::TaskManager, None).is_none(),
            "nor as a socket bound to no path"
        );
        assert!(
            take_listener(ListenerRole::Control, Some(&legacy)).is_none(),
            "nor for another role"
        );
        assert!(take_listener(ListenerRole::TaskManager, Some(&legacy)).is_some());

        // A state that names a path the socket is not bound to: keyed by
        // where it is bound, and the mismatch is noted.
        let passed_fd = {
            use std::os::fd::IntoRawFd as _;
            dup_cloexec(legacy_listener.as_raw_fd()).unwrap().into_raw_fd()
        };
        let misnamed = PassedListener {
            role: ListenerRole::TaskManager,
            fd: passed_fd,
            path: Some(run.clone()),
        };
        let adopted = adopt_passed(&mut state(), &misnamed, &mut notes).expect("adopted");
        assert_eq!(adopted.path.as_deref(), Some(legacy.as_path()));
        assert!(!adopted_listener_at(ListenerRole::TaskManager, &run));
        assert!(
            notes.iter().any(|note| note.contains("bound to")),
            "{notes:?}"
        );
    }

    /// The daemon binds each socket through a private staging directory
    /// (`ah_ipc::IpcListener::bind_owner_only`: `<dir>/.<random>/s`, linked to
    /// its final path), so `getsockname(2)` names the staging path. Such a
    /// socket is adopted at the final path in the directory it was bound in,
    /// and never at a path in another directory: the `run/` socket is not
    /// taken for the transition path, nor the reverse. Before this check, the
    /// image an in-place exec started compared the staging path with the
    /// final one, adopted nothing, and refused its own passed sockets as
    /// served by another process.
    #[test]
    fn a_socket_bound_through_a_staging_directory_is_adopted_at_its_final_path() {
        let _state = listener_state_for_test();
        let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
        let legacy = dir.path().join("task-manager.sock");
        let run_dir = dir.path().join("run");
        let run = run_dir.join("task-manager.sock");
        std::fs::create_dir_all(&run_dir).unwrap();
        let stage = |final_path: &Path| {
            let staging = final_path.parent().unwrap().join(".stage1");
            std::fs::create_dir(&staging).unwrap();
            let staged = staging.join("s");
            let listener = std::os::unix::net::UnixListener::bind(&staged).unwrap();
            std::fs::hard_link(&staged, final_path).unwrap();
            std::fs::remove_file(&staged).unwrap();
            std::fs::remove_dir(&staging).unwrap();
            (listener, staged)
        };
        let (legacy_listener, legacy_staged) = stage(&legacy);
        let (run_listener, run_staged) = stage(&run);
        let mut notes = Vec::new();
        for listener in [&legacy_listener, &run_listener] {
            let fd = {
                use std::os::fd::IntoRawFd as _;
                dup_cloexec(listener.as_raw_fd()).unwrap().into_raw_fd()
            };
            let passed = PassedListener {
                role: ListenerRole::TaskManager,
                fd,
                path: None,
            };
            adopt_passed(&mut state(), &passed, &mut notes).expect("adopted");
        }
        assert_eq!(
            adopted_listeners(),
            vec![
                (ListenerRole::TaskManager, Some(legacy_staged.clone())),
                (ListenerRole::TaskManager, Some(run_staged.clone())),
            ],
            "keyed by the staging paths the sockets report"
        );
        assert!(adopted_listener_at(ListenerRole::TaskManager, &legacy));
        assert!(adopted_listener_at(ListenerRole::TaskManager, &run));
        let taken_run = take_listener(ListenerRole::TaskManager, Some(&run)).expect("run/");
        assert_eq!(bound_unix_path(taken_run.as_raw_fd()), Some(run_staged));
        let taken_legacy =
            take_listener(ListenerRole::TaskManager, Some(&legacy)).expect("transition path");
        assert_eq!(
            bound_unix_path(taken_legacy.as_raw_fd()),
            Some(legacy_staged)
        );
        assert!(
            !bound_for(&dir.path().join(".x").join("s"), &run),
            "a socket staged in AH_HOME is not the run/ socket"
        );
        assert!(
            !bound_for(&dir.path().join("x").join("s"), &dir.path().join("x.sock")),
            "only a dot-named staging directory counts"
        );
    }

    /// AD-AREQ10: once the image is ready, every passed listener nothing took
    /// is closed, its registered duplicate too, so it does not listen on
    /// with nobody accepting (a client would wait in its queue). Only that
    /// one: the taken socket of the same role stays registered.
    #[test]
    fn no_passed_listener_nothing_took_remains_after_ready() {
        let _state = listener_state_for_test();
        let (_dir, (legacy, legacy_listener), (run, run_listener)) = two_task_manager_sockets();
        let mut notes = Vec::new();
        for listener in [&legacy_listener, &run_listener] {
            let fd = {
                use std::os::fd::IntoRawFd as _;
                dup_cloexec(listener.as_raw_fd()).unwrap().into_raw_fd()
            };
            let passed = PassedListener {
                role: ListenerRole::TaskManager,
                fd,
                path: None,
            };
            adopt_passed(&mut state(), &passed, &mut notes).expect("adopted");
        }
        // The test's own listeners stand for the previous image's, which the
        // exec closed.
        drop(legacy_listener);
        drop(run_listener);
        let taken = take_listener(ListenerRole::TaskManager, Some(&legacy)).expect("taken");
        mark_ready();
        assert!(
            adopted_listeners().is_empty(),
            "nothing passed is left untaken"
        );
        assert_eq!(
            registered_listeners(),
            vec![(ListenerRole::TaskManager, Some(legacy.clone()))],
            "only the taken socket stays registered"
        );
        let refused = std::os::unix::net::UnixStream::connect(&run)
            .expect_err("the untaken run/ socket is closed");
        assert_eq!(
            refused.kind(),
            io::ErrorKind::ConnectionRefused,
            "{refused}"
        );
        std::os::unix::net::UnixStream::connect(&legacy).expect("the taken socket listens");
        drop(taken);
    }

    /// AD-AREQ10 and the fallback to a build that predates `run/` (a
    /// downgrade, or step 6 of the in-place hand-over): the state an exec
    /// writes still decodes with the shape such a build reads (no `path`), and
    /// its first task-manager socket is the transition path, which that
    /// build, taking the first socket of a role, takes as the one it knows.
    #[test]
    fn a_build_that_predates_run_decodes_the_state_and_finds_the_transition_path_first() {
        /// The exec state as a build before AD-AREQ10 decodes it.
        #[derive(Deserialize)]
        struct PreMovePassed {
            role: ListenerRole,
            fd: RawFd,
        }
        #[derive(Deserialize)]
        struct PreMoveState {
            #[allow(dead_code)]
            pid: u32,
            listeners: Vec<PreMovePassed>,
        }
        let _state = listener_state_for_test();
        let (_dir, (legacy, legacy_listener), (_run, run_listener)) = two_task_manager_sockets();
        // The daemon's registration order (`TaskManagerSockets::bind_order`).
        register_listener(ListenerRole::TaskManager, legacy_listener.as_fd()).unwrap();
        register_listener(ListenerRole::TaskManager, run_listener.as_fd()).unwrap();
        let listeners = registered_duplicates();
        let exec_state = ExecState {
            requested_at_ms: 0,
            pid: 1,
            request_id: "r".into(),
            fallback: true,
            restart: false,
            program: None,
            listeners: passed_listeners(&listeners),
        };
        let bytes = serde_json::to_vec(&exec_state).unwrap();
        let older: PreMoveState =
            serde_json::from_slice(&bytes).expect("a build that predates run/ decodes the state");
        let first = older
            .listeners
            .iter()
            .find(|passed| passed.role == ListenerRole::TaskManager)
            .expect("a task-manager socket");
        assert_eq!(
            bound_unix_path(first.fd).as_deref(),
            Some(legacy.as_path()),
            "the first task-manager socket is the transition path"
        );
    }

    /// Only listening sockets are adopted.
    #[test]
    fn only_a_listening_socket_is_adopted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let listener = std::os::unix::net::UnixListener::bind(dir.path().join("s")).unwrap();
        let dup = dup_cloexec(listener.as_raw_fd()).unwrap();
        let raw = {
            use std::os::fd::IntoRawFd as _;
            dup.into_raw_fd()
        };
        let adopted = adopt_descriptor(raw).expect("a listening socket");
        drop(adopted);
        let file = std::fs::File::open(dir.path()).unwrap();
        assert!(adopt_descriptor(file.as_raw_fd()).is_err(), "a directory");
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(
            adopt_descriptor(a.as_raw_fd()).is_err(),
            "a connected socket"
        );
    }

    /// A daemon of a build that predates the in-place hand-over ignores the
    /// request (`SIGWINCH`'s default disposition), and the coordinator says
    /// what to do. That must be a command that exists: it named
    /// `ah server stop`, which no `ah` has (issue
    /// `2026-12-08-an-activation-names-ah-server-stop-which-does-not-exist`).
    /// The daemon's own clean stop is `SIGTERM`, by its pid.
    #[test]
    fn a_daemon_that_ignores_the_request_is_named_with_a_stop_that_exists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        // `sleep` ignores SIGWINCH, as a daemon that predates the hand-over does.
        let mut old = std::process::Command::new("sleep").arg("30").spawn().expect("sleep");
        let pid = old.id();
        let target = std::path::Path::new("/bin/sh");
        let outcome = hand_over_in_place_with(
            &pid_file,
            pid,
            target,
            &ExecRuntime::default(),
            InPlaceBudgets {
                take: Duration::from_millis(300),
                total: Duration::from_secs(5),
            },
        );
        let _ = old.kill();
        let _ = old.wait();
        assert!(
            matches!(outcome, Ok(InPlaceOutcome::NotTaken)),
            "an ignored request is reported as not taken: {outcome:?}"
        );
        let error = not_taken_message(pid, "It was not stopped");
        assert!(
            error.contains("did not take the in-place hand-over request"),
            "{error}"
        );
        assert!(
            !error.contains("ah server stop"),
            "the error names a command no `ah` has: {error}"
        );
        assert!(
            error.contains(&format!("kill -TERM {pid}")),
            "the error names the daemon's clean stop by its pid: {error}"
        );
    }

    /// A stand-in for a daemon of a build that predates the in-place
    /// hand-over: it holds `pid_file`'s instance lock (when `hold_lock`),
    /// ignores `SIGWINCH`, and ends on `SIGTERM`; its PID file names it with
    /// `version`.
    fn pre_handover_daemon(pid_file: &Path, version: &str, hold_lock: bool) -> std::process::Child {
        let lock = crate::pidfile::instance_lock_path(pid_file);
        let script = if hold_lock {
            r#"exec 9>"$1"; flock -x 9; exec sleep 60"#
        } else {
            r#"exec sleep 60"#
        };
        let child = std::process::Command::new("bash")
            .args(["-c", script, "pre-handover-daemon"])
            .arg(&lock)
            .spawn()
            .expect("the stand-in daemon");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while hold_lock && !crate::pidfile::daemon_instance_running(pid_file) {
            assert!(
                std::time::Instant::now() < deadline,
                "the stand-in took its lock"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let record = serde_json::json!({
            "pid": child.id(),
            "version": version,
            "started_at": "2026-12-09T00:00:00Z",
            "control_sock": pid_file.with_extension("sock"),
        });
        std::fs::write(pid_file, record.to_string()).expect("the PID file");
        child
    }

    fn exited(child: &mut std::process::Child, within: Duration) -> bool {
        let deadline = std::time::Instant::now() + within;
        loop {
            if child.try_wait().expect("try_wait").is_some() {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Operator decision of 2026-12-09: a daemon proven by its PID file and
    /// instance lock to be this user's Agent Harbor daemon of an older build,
    /// which ignored the in-place request, is stopped by the activation
    /// itself (`SIGTERM`, a bounded wait), not left for the operator.
    #[test]
    fn a_proven_pre_handover_daemon_that_ignored_the_request_is_stopped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_file_in(dir.path());
        let mut old = pre_handover_daemon(&pid_file, "0.6.17-dev", true);
        let pid = old.id();
        let stopped = stop_daemon_that_ignored_the_request(
            &pid_file,
            pid,
            "0.6.26-dev",
            Duration::from_secs(10),
        );
        let gone = exited(&mut old, Duration::from_secs(5));
        if !gone {
            let _ = old.kill();
            let _ = old.wait();
        }
        stopped.expect("the proven daemon is stopped");
        assert!(gone, "the daemon exited");
        assert!(
            !crate::pidfile::daemon_instance_running(&pid_file),
            "its instance lock is released"
        );
    }

    /// Negative controls: what the activation cannot prove it does not stop.
    /// A process that holds no instance lock is not this PID file's daemon,
    /// and a daemon that already advertises the target version is not an
    /// older build; both are left running, and the error names the operator
    /// action.
    #[test]
    fn an_unproven_daemon_is_never_stopped() {
        for (hold_lock, version, why) in [
            (false, "0.6.17-dev", "no instance lock"),
            (true, "0.6.26-dev", "already the target version"),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let pid_file = pid_file_in(dir.path());
            let mut process = pre_handover_daemon(&pid_file, version, hold_lock);
            let pid = process.id();
            let outcome = stop_daemon_that_ignored_the_request(
                &pid_file,
                pid,
                "0.6.26-dev",
                Duration::from_secs(2),
            );
            let still_running = !exited(&mut process, Duration::from_millis(500));
            let _ = process.kill();
            let _ = process.wait();
            let error = format!("{:#}", outcome.expect_err(why));
            assert!(still_running, "{why}: the process was left running");
            assert!(
                error.contains(&format!("kill -TERM {pid}")),
                "{why}: {error}"
            );
        }
    }
}
