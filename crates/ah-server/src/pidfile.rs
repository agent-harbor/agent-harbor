// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! PID file shape and helpers shared between the daemon (`ah daemon serve`)
//! and CLI clients (`ah_server::client::ensure_daemon_running`).
//!
//! The on-disk shape is the M2 subset of the schema documented in
//! `Auto-Daemonization.md` §_PID file_; later milestones extend it with
//! `rest`, `task_manager_sock`, and `acp_sock` fields.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ah_domain_types::BuildIdentity;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

/// The PID file a daemon publishes.
///
/// Every field besides the first four is optional, so a file an older daemon
/// wrote still reads. `Default` gives an empty file, for test fixtures and
/// writers that fill only the fields they know (`..Default::default()`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonPidFile {
    pub pid: u32,
    pub version: String,
    pub started_at: String,
    pub control_sock: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest: Option<RestEndpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet: Option<RestEndpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_sock: Option<PathBuf>,
    /// The task-manager socket every reader knows. A daemon with its own
    /// `AH_HOME` names its transition path `$AH_HOME/task-manager.sock` here
    /// while it also serves [`Self::task_manager_run_sock`]: older recorders
    /// and older hot-upgrade successors read only this field
    /// (`specs/Auto-Daemonization.md` AD-AREQ10). A current reader asks
    /// [`Self::task_manager_socks`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_manager_sock: Option<PathBuf>,
    /// The task-manager socket in the `AH_HOME` daemon's own directory,
    /// `$AH_HOME/run/task-manager/task-manager.sock` (AD-AREQ10), which a current client
    /// prefers and a sandboxed workload is handed. `None` for a daemon without
    /// that layout and in a file an older daemon wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_manager_run_sock: Option<PathBuf>,
    /// Why an `AH_HOME` daemon serves no `run/task-manager/` socket although
    /// its layout has one: the leaf directory failed its owner or mode check
    /// (`specs/Auto-Daemonization.md` AD-AREQ10), so the daemon serves the
    /// transition path alone. The reason names the path. `ah daemon status`
    /// prints it and the `daemon` health check reports it. `None` when there
    /// is no problem, and in a file an older daemon wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_manager_run_sock_problem: Option<String>,
    /// The commit the daemon's binary was built from, when the build embeds
    /// one (`ah daemon status`, specs/Fleet-Observability.md § 4.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The file the daemon logs to, when it logs to one; `None` for a daemon
    /// that logs to stderr only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_file: Option<PathBuf>,
    /// The daemon database the server opened (`AH_DAEMON_DB_PATH`, else
    /// `<AH_HOME>/daemon.sqlite`, else the platform default). Files of the
    /// server's state sit beside it, the WebUI password among them, so a
    /// command acting on the running server (`ah server set-password`) finds
    /// them here instead of recomputing a path from its own environment. It is
    /// not the access point's fleet database (`--db-path`). `None` in a file
    /// written by a server that predates the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<PathBuf>,
    /// The build channel and checkout id of the daemon that wrote the file
    /// ([Local-State-Channels.md § Runtime endpoints and the handshake](../../../specs/Local-State-Channels.md#runtime-endpoints-and-the-handshake)),
    /// stored flat as `"channel"` and `"checkout_id"`. A daemon writes its own
    /// identity, [`BuildIdentity::current`]. `None` when the file has no
    /// recognizable `channel` (a daemon that predates DBISO-M1).
    ///
    /// DBISO-M1 records and logs the identity only; refusing a daemon of
    /// another channel or checkout is DBISO-M2's, once the channels have
    /// endpoints of their own.
    #[serde(flatten)]
    pub build: Option<BuildIdentity>,
    /// The executable file the daemon runs (device and inode of
    /// `/proc/self/exe` on Linux, of `current_exe()` on other Unix systems),
    /// as the daemon itself read it at startup. `None` on Windows and in a
    /// file written by a daemon that predates the field.
    ///
    /// A client compares it with its own executable when it may not read
    /// `/proc/<pid>/exe`, which the kernel refuses for a non-dumpable
    /// daemon (APR-AREQ6), so it still recognizes a daemon of its own
    /// package ([`crate::current_build::runs_this_package`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<ExecutableIdentity>,
    /// The daemon's `AH_RUNTIME_ROOT` at startup (the installed package its
    /// launcher runs from). `None` when the daemon had none, and in a file
    /// written by a daemon that predates [`Self::executable`]: a reader tells
    /// the two apart by whether `executable` is present. Read in place of
    /// `/proc/<pid>/environ` when that is refused, as `executable` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_root: Option<PathBuf>,
    /// The daemon's `AH_ACTIVATION_STORE` at startup (the activation store
    /// whose installed version it runs), `None` when it had none. The
    /// activation keep rule (`ah upgrade apply`, specs/Daemon-Hot-Upgrades.md)
    /// reads it in place of `/proc/<pid>/environ` when that is refused, as
    /// [`Self::runtime_root`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_store: Option<PathBuf>,
    /// The daemon's `PATH` at startup, `None` when it had none or it is not
    /// UTF-8. A hand-over successor inherits its predecessor's `PATH`
    /// (specs/Live-Upgrades.md OD-18), read from `/proc/<pid>/environ`, and
    /// reads this instead when that is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_env: Option<String>,
    /// The hub replica this server runs as (`AH_NODE_ID`), in `db-claimed`
    /// coordination only: its state directory belongs to that node
    /// (`specs/CLI/server.md` § "ENVIRONMENT (hub replicas)", FHA-M8 G7).
    /// `None` on a single node and in a file an older server wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
}

impl DaemonPidFile {
    /// The task-manager sockets the daemon serves, in the order a current
    /// client tries them: [`Self::task_manager_run_sock`], then
    /// [`Self::task_manager_sock`] (AD-AREQ10). Empty for a daemon without
    /// recording.
    pub fn task_manager_socks(&self) -> Vec<PathBuf> {
        let mut socks: Vec<PathBuf> = self.task_manager_run_sock.iter().cloned().collect();
        if let Some(sock) = self.task_manager_sock.as_ref() {
            if !socks.contains(sock) {
                socks.push(sock.clone());
            }
        }
        socks
    }

    /// The task-manager socket a current client prefers (the first of
    /// [`Self::task_manager_socks`]).
    pub fn preferred_task_manager_sock(&self) -> Option<&Path> {
        self.task_manager_run_sock.as_deref().or(self.task_manager_sock.as_deref())
    }
}

/// The identity of an executable file: the device and inode it lives at.
///
/// It names the binary actually running, past every wrapper script, and a
/// rebuilt binary is a new file (cargo and Nix write new inodes), so two
/// processes with equal identities run the same build of the same binary.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct ExecutableIdentity {
    pub device: u64,
    pub inode: u64,
}

impl ExecutableIdentity {
    /// The identity of the file at `path`, following symlinks (so
    /// `/proc/<pid>/exe` gives the running binary's).
    #[cfg(unix)]
    pub fn of_path(path: &Path) -> std::io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::metadata(path)?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    /// The identity of the executable the calling process runs. `None` when
    /// it cannot be read, and on Windows, which has no inode to compare.
    pub fn of_current_process() -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            Self::of_path(Path::new("/proc/self/exe")).ok()
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        {
            Self::of_path(&std::env::current_exe().ok()?).ok()
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestEndpoint {
    pub host: String,
    pub port: u16,
}

/// Legacy `webui.pid` shim shape — matches what the Electron GUI expects per
/// `specs/Agent-Harbor-GUI.md` §_PID File and Port Discovery_. Written
/// by the daemon while the unified daemon is the canonical REST host so that
/// existing GUI process discovery keeps working during the deprecation
/// window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WebuiPidShim {
    pub pid: u32,
    pub port: u16,
    pub host: String,
    pub started_at: String,
}

/// Atomically write the PID file via `write <path>.tmp` + `rename`.
pub fn write_pid_file_atomic(path: &Path, contents: &DaemonPidFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating PID file parent {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(contents).context("serializing PID file")?;
    let tmp = path.with_extension("pid.tmp");
    fs::write(&tmp, json.as_bytes())
        .with_context(|| format!("writing temporary PID file {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("renaming PID file into place {}", path.display()))?;
    Ok(())
}

/// Read and parse the PID file. Returns an error when the file exists but
/// cannot be parsed; returns `Ok(None)` when the file does not exist.
pub fn read_pid_file_opt(path: &Path) -> Result<Option<DaemonPidFile>> {
    match fs::read_to_string(path) {
        Ok(s) => {
            let parsed: DaemonPidFile = serde_json::from_str(&s)
                .with_context(|| format!("parsing PID file {}", path.display()))?;
            Ok(Some(parsed))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading PID file {}", path.display())),
    }
}

/// Strict variant: errors when the file is missing.
pub fn read_pid_file(path: &Path) -> Result<DaemonPidFile> {
    read_pid_file_opt(path)?.ok_or_else(|| anyhow!("PID file does not exist: {}", path.display()))
}

/// Atomically write the legacy `webui.pid` shim file in the GUI-expected JSON
/// shape (`{ pid, port, host, started_at }`).
pub fn write_webui_pid_shim(
    path: &Path,
    pid: u32,
    host: &str,
    port: u16,
    started_at: &str,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let shim = WebuiPidShim {
        pid,
        port,
        host: host.to_string(),
        started_at: started_at.to_string(),
    };
    let json = serde_json::to_string_pretty(&shim).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("pid.tmp");
    fs::write(&tmp, json.as_bytes())?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Resolve the legacy `webui.pid` shim path. Honors `AH_HOME` (placing the
/// file at `$AH_HOME/webui.pid`); otherwise mirrors the algorithm webui used
/// historically: `dirs::data_dir()/agent-harbor/webui.pid`. A separate
/// `AH_WEBUI_PID_FILE` override is supported for tests.
pub fn default_webui_pid_shim_path() -> PathBuf {
    if let Ok(p) = std::env::var("AH_WEBUI_PID_FILE") {
        return PathBuf::from(p);
    }
    if let Ok(ah_home) = std::env::var("AH_HOME") {
        return PathBuf::from(ah_home).join("webui.pid");
    }
    let base_dir = dirs::data_dir().unwrap_or_else(|| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join(".local")
            .join("share")
    });
    base_dir.join("agent-harbor").join("webui.pid")
}

/// Path of the lock a daemon holds for its whole life, next to its PID file
/// (`server.pid` → `server.pid.instance-lock`).
///
/// The PID file says *where* a daemon is; this lock says *whether* one is
/// running, and it answers the same way from every process that can open the
/// file. `kill(pid, 0)` does not: from a sandboxed process in its own PID
/// namespace a live host daemon's pid does not exist, so a client there
/// judged the daemon dead, deleted its PID file and control socket, and the
/// next host command started a second daemon beside the first
/// (issue `2026-10-07-a-second-per-user-daemon-starts-beside-a-live-one`, fixed in `b25cf14af8`).
pub fn instance_lock_path(pid_file: &Path) -> PathBuf {
    pid_file.with_extension("pid.instance-lock")
}

/// The held daemon instance lock; released when dropped (or the process exits).
#[derive(Debug)]
pub struct DaemonInstanceLock {
    _file: fs::File,
}

impl DaemonInstanceLock {
    /// Whether the lock file at `pid_file`'s instance-lock path is still the
    /// file this lock is held on. `false` once that file is removed or
    /// replaced: a daemon started then takes a lock of its own on the new
    /// file, and this one no longer says whether a daemon is running.
    /// Unix only (`true` elsewhere, where the identity cannot be compared).
    pub fn still_at(&self, pid_file: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let Ok(held) = self._file.metadata() else {
                return true;
            };
            match fs::metadata(instance_lock_path(pid_file)) {
                Ok(current) => current.dev() == held.dev() && current.ino() == held.ino(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(_) => true,
            }
        }
        #[cfg(not(unix))]
        {
            let _ = pid_file;
            true
        }
    }
}

/// Take the daemon instance lock for `pid_file`, waiting until `deadline`.
///
/// Returns `Ok(None)` when another live process still holds it at the
/// deadline: a daemon is already running for this PID file. Waiting (rather
/// than failing on first contention) covers a client's momentary liveness
/// probe and a hot-upgrade predecessor that is still draining.
pub async fn acquire_instance_lock(
    pid_file: &Path,
    deadline: std::time::Instant,
) -> Result<Option<DaemonInstanceLock>> {
    use fs2::FileExt;

    let path = instance_lock_path(pid_file);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating parent of {}", path.display()))?;
    }
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("opening daemon instance lock {}", path.display()))?;
    loop {
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => return Ok(Some(DaemonInstanceLock { _file: file })),
            Err(err) if is_lock_contention(&err) => {
                if std::time::Instant::now() >= deadline {
                    return Ok(None);
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("locking daemon instance lock {}", path.display()));
            }
        }
    }
}

/// Whether some process currently holds the daemon instance lock for
/// `pid_file`, i.e. a daemon for it is running — from any PID namespace.
/// A missing lock file means no daemon of this generation is running.
pub fn daemon_instance_running(pid_file: &Path) -> bool {
    use fs2::FileExt;

    let Ok(file) = fs::OpenOptions::new().read(true).open(instance_lock_path(pid_file)) else {
        return false;
    };
    match FileExt::try_lock_shared(&file) {
        Ok(()) => {
            let _ = FileExt::unlock(&file);
            false
        }
        Err(err) => is_lock_contention(&err),
    }
}

/// Whether the daemon recorded in `pid_file` as `pid` is running: it holds
/// the instance lock, or (for a daemon predating the lock) its pid is alive.
pub fn daemon_is_running(pid_file: &Path, pid: u32) -> bool {
    daemon_instance_running(pid_file) || is_pid_alive(pid)
}

/// Does `error` mean "another process already holds this lock" (the daemon
/// spawn lock or the daemon instance lock) rather than a hard failure?
///
/// [`fs2::FileExt::try_lock_exclusive`] reports contention with the platform's
/// own error code, and only the unix code has a matching [`ErrorKind`]:
///
/// * unix — `flock(LOCK_EX | LOCK_NB)` fails with `EWOULDBLOCK`, which `std`
///   decodes to [`ErrorKind::WouldBlock`].
/// * Windows — `LockFileEx` with `LOCKFILE_FAIL_IMMEDIATELY` fails with
///   `ERROR_LOCK_VIOLATION` (33), which is absent from `std`'s Windows error
///   decoding and therefore arrives as the unstable `Uncategorized` kind.
///   `ERROR_SHARING_VIOLATION` (32) can surface for the same reason on
///   filesystems that report a conflicting open instead.
///
/// Matching only `WouldBlock` turns the *first* contended acquisition on
/// Windows into a hard error, so concurrent clients stop serializing their
/// spawn decisions and each races to fork its own daemon instead of waiting for
/// the winner's PID file.
///
/// Deliberately narrow: a genuine failure (`ERROR_ACCESS_DENIED`,
/// `ERROR_INVALID_HANDLE`, a full disk) must still abort immediately rather
/// than be retried until `deadline` and then reported as a misleading timeout
/// that discards the real cause.
///
/// The same predicate is duplicated in `ah-credentials/src/storage.rs`,
/// `ah-cli/src/vm/recipe.rs`, `ah-agents/src/session_watchers/recorder_ingest.rs`
/// and `cargo-test-catalog/src/execution/concurrency.rs`. No crate in the
/// workspace is shared by all of those (`cargo-test-catalog` has no internal
/// dependencies at all), so consolidating them needs its own change rather than
/// a new dependency edge here.
pub(crate) fn is_lock_contention(error: &std::io::Error) -> bool {
    if error.kind() == ErrorKind::WouldBlock {
        return true;
    }
    let contended = fs2::lock_contended_error();
    if error.raw_os_error().is_some() && error.raw_os_error() == contended.raw_os_error() {
        return true;
    }
    #[cfg(windows)]
    {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) {
            return true;
        }
    }
    false
}

/// Whether `pid` has exited and only awaits reaping by its parent: state `Z`
/// in `/proc/<pid>/stat` on Linux, and on macOS a pid that `kill(pid, 0)` finds
/// while `proc_pidinfo` refuses with `ESRCH`. `false` on other platforms, which
/// have neither reader.
///
/// [`is_pid_alive`] answers `true` for such a process, because `kill(pid, 0)`
/// succeeds until the parent reaps it. Code that waits for a daemon it asked to
/// stop must not mistake that for a daemon still running: a daemon spawned by
/// the waiting process's own parent (a test harness, a supervisor that has not
/// reaped yet) stays a zombie for as long as the waiter keeps it unreaped.
pub fn is_zombie(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                // `pid (comm) S ...`: comm may contain spaces, so split after
                // the last ')'.
                stat.rsplit_once(')')
                    .and_then(|(_, rest)| rest.split_whitespace().next().map(|s| s == "Z"))
            })
            .unwrap_or(false)
    }
    // XNU has no `/proc`. `proc_pidinfo` answers `ESRCH` for a zombie exactly
    // as it does for a pid that does not exist, and `ah-proc-inspect` already
    // tells the two apart with `kill(pid, 0)`: `ProcessExited` means "the pid
    // exists and the kernel will not describe it", which IS a zombie (see
    // `macos::libproc::map_errno`). Any other answer -- a live process, a
    // permission refusal, a pid that is gone -- is not one.
    //
    // This matters beyond the tests. `is_pid_alive` is `kill(pid, 0)`, which
    // SUCCEEDS for a zombie, so without this `ensure_daemon_stopped` could
    // never confirm that a SIGTERM'd daemon had stopped on macOS whenever its
    // parent had not yet reaped it: the client refused to replace a daemon
    // that had already exited.
    #[cfg(target_os = "macos")]
    {
        matches!(
            ah_proc_inspect::macos::libproc::short_info(pid),
            Err(ah_proc_inspect::InspectError::ProcessExited(_))
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        false
    }
}

/// Liveness check for daemon PID files.
///
/// Unix uses `kill(pid, 0)` and treats `EPERM` as alive (the process
/// exists; we just lack permission to signal it). Windows opens the process
/// with limited query access and verifies that its exit code is still active.
pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }

    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        errno == libc::EPERM
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        const STILL_ACTIVE: u32 = 259;

        // SAFETY: OpenProcess returns either a valid process handle or null.
        // The handle is closed on every successful path before returning.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut exit_code = 0;
            let ok = GetExitCodeProcess(handle, &mut exit_code);
            CloseHandle(handle);
            ok != 0 && exit_code == STILL_ACTIVE
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PID file an older daemon wrote, with no `commit` or `log_file`, still
    /// reads, and its build identity is kept: `ah daemon status` then prints
    /// `not reported` for the two (specs/Fleet-Observability.md § 4.2).
    #[test]
    fn an_older_daemons_pid_file_reads_without_commit_or_log_file() {
        let older = r#"{"pid": 42, "version": "0.6.16", "started_at": "2026-11-05T00:00:00Z",
            "control_sock": "/tmp/ah.sock", "channel": "release"}"#;
        let parsed: DaemonPidFile = serde_json::from_str(older).expect("an older PID file reads");
        assert_eq!(parsed.commit, None);
        assert_eq!(parsed.log_file, None);
        assert!(
            parsed.build.is_some(),
            "the build identity is kept: {parsed:?}"
        );
        // And a newer file round-trips its two fields.
        let newer = DaemonPidFile {
            commit: Some("3c6591578f8a".to_string()),
            log_file: Some(PathBuf::from("/var/log/ah/daemon.log")),
            ..parsed
        };
        let text = serde_json::to_string(&newer).unwrap();
        let back: DaemonPidFile = serde_json::from_str(&text).unwrap();
        assert_eq!(back.commit.as_deref(), Some("3c6591578f8a"));
        assert_eq!(back.log_file, Some(PathBuf::from("/var/log/ah/daemon.log")));
        assert!(back.build.is_some(), "{text}");
    }

    /// A PID file a daemon wrote before it published its executable identity,
    /// runtime root, activation store and `PATH` still reads, with none of
    /// them; a newer file round-trips them, and a daemon without a runtime root writes no `runtime_root`
    /// (issue `2026-11-17-a-client-cannot-tell-that-a-non-dumpable-daemon-runs-its-own-package`).
    #[test]
    fn an_older_daemons_pid_file_reads_without_the_executable_identity() {
        let older = r#"{"pid": 42, "version": "0.6.16", "started_at": "2026-11-05T00:00:00Z",
            "control_sock": "/tmp/ah.sock", "channel": "release", "commit": "3c6591578f8a"}"#;
        let parsed: DaemonPidFile = serde_json::from_str(older).expect("an older PID file reads");
        assert_eq!(parsed.executable, None);
        assert_eq!(parsed.runtime_root, None);
        assert_eq!(parsed.activation_store, None);
        assert_eq!(parsed.path_env, None);
        assert!(parsed.build.is_some(), "{parsed:?}");
        let text = serde_json::to_string(&parsed).unwrap();
        for field in ["executable", "runtime_root", "activation_store", "path_env"] {
            assert!(!text.contains(field), "{field}: {text}");
        }

        let newer = DaemonPidFile {
            executable: Some(ExecutableIdentity {
                device: 2049,
                inode: 1_234_567,
            }),
            runtime_root: Some(PathBuf::from("/nix/store/abc-agent-harbor")),
            activation_store: Some(PathBuf::from("/home/u/.local/state/ah/activation")),
            path_env: Some("/home/u/.nix-profile/bin:/usr/bin".into()),
            ..parsed.clone()
        };
        let text = serde_json::to_string(&newer).unwrap();
        assert!(
            text.contains(r#""executable":{"device":2049,"inode":1234567}"#),
            "{text}"
        );
        let back: DaemonPidFile = serde_json::from_str(&text).unwrap();
        assert_eq!(back, newer);

        let without_root = DaemonPidFile {
            runtime_root: None,
            ..newer
        };
        let text = serde_json::to_string(&without_root).unwrap();
        assert!(!text.contains("runtime_root"), "{text}");
        assert_eq!(
            serde_json::from_str::<DaemonPidFile>(&text).unwrap(),
            without_root
        );
    }

    /// The identity a process reads of itself is that of the file it runs.
    #[cfg(unix)]
    #[test]
    fn the_current_process_identity_is_its_executable_file() {
        let own = ExecutableIdentity::of_current_process().expect("readable");
        let exe = std::env::current_exe().unwrap();
        assert_eq!(ExecutableIdentity::of_path(&exe).unwrap(), own);
    }

    /// An exited, unreaped child is alive to a pid probe but is a zombie; once
    /// reaped it is neither. This is the state a daemon stopped by its own
    /// parent's child is in, which `ah session list`'s restart must treat as
    /// exited.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_exited_unreaped_child_is_a_zombie_not_a_running_process() {
        let mut child = std::process::Command::new("true").spawn().expect("spawn `true`");
        let pid = child.id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !is_zombie(pid) {
            assert!(
                std::time::Instant::now() < deadline,
                "child {pid} never became a zombie"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            is_pid_alive(pid),
            "a pid probe cannot see that a zombie exited"
        );
        child.wait().expect("reap the child");
        assert!(!is_zombie(pid));
    }

    #[test]
    fn pid_file_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.pid");
        let contents = DaemonPidFile {
            pid: 4242,
            version: "0.0.0-test".into(),
            started_at: "2026-05-01T00:00:00Z".into(),
            control_sock: PathBuf::from("/tmp/test.sock"),
            ..Default::default()
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        assert!(path.exists());
        let parsed = read_pid_file(&path).unwrap();
        assert_eq!(parsed, contents);
    }

    #[test]
    fn pid_file_with_rest_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.pid");
        let contents = DaemonPidFile {
            pid: 4242,
            version: "0.0.0-test".into(),
            started_at: "2026-05-01T00:00:00Z".into(),
            control_sock: PathBuf::from("/tmp/test.sock"),
            rest: Some(RestEndpoint {
                host: "127.0.0.1".into(),
                port: 3001,
            }),
            ..Default::default()
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        let parsed = read_pid_file(&path).unwrap();
        assert_eq!(parsed, contents);
    }

    #[test]
    fn pid_file_with_fleet_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.pid");
        let contents = DaemonPidFile {
            pid: 4242,
            version: "0.0.0-test".into(),
            started_at: "2026-05-01T00:00:00Z".into(),
            control_sock: PathBuf::from("/tmp/test.sock"),
            rest: Some(RestEndpoint {
                host: "127.0.0.1".into(),
                port: 3001,
            }),
            fleet: Some(RestEndpoint {
                host: "127.0.0.1".into(),
                port: 4433,
            }),
            ..Default::default()
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        let parsed = read_pid_file(&path).unwrap();
        assert_eq!(parsed, contents);
    }

    #[test]
    fn pid_file_with_acp_sock_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.pid");
        let contents = DaemonPidFile {
            pid: 4242,
            version: "0.0.0-test".into(),
            started_at: "2026-05-01T00:00:00Z".into(),
            control_sock: PathBuf::from("/tmp/test.sock"),
            acp_sock: Some(PathBuf::from("/tmp/acp.sock")),
            ..Default::default()
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        let parsed = read_pid_file(&path).unwrap();
        assert_eq!(parsed, contents);
    }

    #[test]
    fn pid_file_with_task_manager_sock_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.pid");
        let contents = DaemonPidFile {
            pid: 4242,
            version: "0.0.0-test".into(),
            started_at: "2026-05-01T00:00:00Z".into(),
            control_sock: PathBuf::from("/tmp/test.sock"),
            task_manager_sock: Some(PathBuf::from("/tmp/task-manager.sock")),
            ..Default::default()
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        let parsed = read_pid_file(&path).unwrap();
        assert_eq!(parsed, contents);
    }

    /// AD-AREQ10 transition: a daemon with both task-manager sockets keeps the
    /// transition path in `task_manager_sock`, which an older reader (a reader
    /// of the file as it was before `task_manager_run_sock`, decoded here with
    /// that shape) still finds; a current reader prefers `run/`. A file an
    /// older daemon wrote has no `task_manager_run_sock`, and a current reader
    /// falls back to `task_manager_sock`.
    ///
    /// @spec specs/Auto-Daemonization.md#pid-file
    #[test]
    fn the_run_socket_is_a_new_field_and_older_readers_keep_the_transition_path() {
        /// The PID file as readers before AD-AREQ10 decode it (its other
        /// fields omitted: serde ignores what a struct does not name).
        #[derive(Deserialize)]
        struct PreRunReader {
            task_manager_sock: Option<PathBuf>,
        }
        let both = DaemonPidFile {
            pid: 1,
            version: "0.0.0-test".into(),
            started_at: "2026-11-25T00:00:00Z".into(),
            control_sock: PathBuf::from("/h/ah-home/daemon.sock"),
            task_manager_sock: Some(PathBuf::from("/h/ah-home/task-manager.sock")),
            task_manager_run_sock: Some(PathBuf::from(
                "/h/ah-home/run/task-manager/task-manager.sock",
            )),
            ..Default::default()
        };
        let text = serde_json::to_string(&both).unwrap();
        let older: PreRunReader = serde_json::from_str(&text).unwrap();
        assert_eq!(
            older.task_manager_sock.as_deref(),
            Some(Path::new("/h/ah-home/task-manager.sock")),
            "an older reader finds the transition path"
        );
        assert_eq!(
            both.task_manager_socks(),
            vec![
                PathBuf::from("/h/ah-home/run/task-manager/task-manager.sock"),
                PathBuf::from("/h/ah-home/task-manager.sock"),
            ],
            "a current reader tries run/ first"
        );
        let older_daemon = DaemonPidFile {
            task_manager_run_sock: None,
            ..both
        };
        let reread: DaemonPidFile =
            serde_json::from_str(&serde_json::to_string(&older_daemon).unwrap()).unwrap();
        assert_eq!(reread.task_manager_run_sock, None);
        assert_eq!(
            reread.task_manager_socks(),
            vec![PathBuf::from("/h/ah-home/task-manager.sock")],
            "an older daemon's file: the one socket it names"
        );
    }

    /// A PID file with `rest` and `acp_sock` but no `task_manager_sock`
    /// (i.e. an M6-vintage file) must still parse so older daemons remain
    /// discoverable after the M7 field addition.
    #[test]
    fn legacy_pid_file_without_task_manager_sock_still_parses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.pid");
        let raw = r#"{
            "pid": 1,
            "version": "0.0.0-test",
            "started_at": "2026-05-01T00:00:00Z",
            "control_sock": "/tmp/test.sock",
            "rest": { "host": "127.0.0.1", "port": 3001 },
            "acp_sock": "/tmp/acp.sock"
        }"#;
        std::fs::write(&path, raw).unwrap();
        let parsed = read_pid_file(&path).unwrap();
        assert!(parsed.task_manager_sock.is_none());
        assert!(parsed.acp_sock.is_some());
    }

    /// An older PID file written without a `rest` field must still parse,
    /// preserving the `Option::is_none()` skip-serializing contract.
    #[test]
    fn legacy_pid_file_without_rest_still_parses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.pid");
        let raw = r#"{
            "pid": 1,
            "version": "0.0.0-test",
            "started_at": "2026-05-01T00:00:00Z",
            "control_sock": "/tmp/test.sock"
        }"#;
        std::fs::write(&path, raw).unwrap();
        let parsed = read_pid_file(&path).unwrap();
        assert!(parsed.rest.is_none());
        assert!(parsed.acp_sock.is_none());
        assert_eq!(parsed.pid, 1);
    }

    /// A PID file with `rest` but no `acp_sock` (i.e. an M5-vintage file)
    /// must still parse so older daemons remain discoverable.
    #[test]
    fn legacy_pid_file_without_acp_sock_still_parses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.pid");
        let raw = r#"{
            "pid": 1,
            "version": "0.0.0-test",
            "started_at": "2026-05-01T00:00:00Z",
            "control_sock": "/tmp/test.sock",
            "rest": { "host": "127.0.0.1", "port": 3001 }
        }"#;
        std::fs::write(&path, raw).unwrap();
        let parsed = read_pid_file(&path).unwrap();
        assert!(parsed.acp_sock.is_none());
        assert!(parsed.rest.is_some());
    }

    /// DBISO-M1: the daemon's build identity is stored flat, as `channel`
    /// and `checkout_id` beside the other fields, and round-trips.
    #[test]
    fn build_identity_is_stored_flat_and_round_trips() {
        use ah_domain_types::BuildChannel;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.pid");
        for build in [
            BuildIdentity {
                channel: BuildChannel::Dev,
                checkout_id: Some("0123456789ab".to_string()),
            },
            BuildIdentity {
                channel: BuildChannel::Release,
                checkout_id: None,
            },
            BuildIdentity::current(),
        ] {
            let contents = DaemonPidFile {
                pid: 1,
                version: "0.0.0-test".to_string(),
                started_at: "2026-10-25T00:00:00Z".to_string(),
                control_sock: PathBuf::from("/tmp/test.sock"),
                build: Some(build.clone()),
                ..Default::default()
            };
            write_pid_file_atomic(&path, &contents).unwrap();
            let raw: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(raw["channel"], build.channel.as_str());
            assert_eq!(
                raw.get("checkout_id").and_then(|v| v.as_str()),
                build.checkout_id.as_deref()
            );
            assert_eq!(read_pid_file(&path).unwrap(), contents);
        }
    }

    /// A PID file written before DBISO-M1 has no `channel`; it still parses,
    /// with no build identity, so such a daemon stays discoverable. A file
    /// naming a channel this build does not know is not mistaken for one.
    #[test]
    fn pid_file_without_a_known_channel_parses_without_build_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.pid");
        let legacy = r#"{
            "pid": 1,
            "version": "0.0.0-test",
            "started_at": "2026-05-01T00:00:00Z",
            "control_sock": "/tmp/test.sock"
        }"#;
        std::fs::write(&path, legacy).unwrap();
        assert_eq!(read_pid_file(&path).unwrap().build, None);

        let unknown = r#"{
            "pid": 1,
            "version": "0.0.0-test",
            "started_at": "2026-05-01T00:00:00Z",
            "control_sock": "/tmp/test.sock",
            "channel": "integration"
        }"#;
        std::fs::write(&path, unknown).unwrap();
        let parsed = read_pid_file(&path).unwrap();
        assert_eq!(parsed.build, None);
        assert_eq!(parsed.pid, 1);
    }

    #[test]
    fn webui_shim_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webui.pid");
        write_webui_pid_shim(&path, 12345, "127.0.0.1", 3001, "2026-05-01T00:00:00Z").unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let parsed: WebuiPidShim = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.pid, 12345);
        assert_eq!(parsed.port, 3001);
        assert_eq!(parsed.host, "127.0.0.1");
        assert_eq!(parsed.started_at, "2026-05-01T00:00:00Z");
    }

    /// `default_webui_pid_shim_path` honors the `AH_WEBUI_PID_FILE` override
    /// before consulting `AH_HOME` or platform defaults.
    #[test]
    #[serial_test::serial]
    fn webui_shim_path_honors_env_override() {
        let prev = std::env::var("AH_WEBUI_PID_FILE").ok();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("custom.pid");
        std::env::set_var("AH_WEBUI_PID_FILE", &target);
        let resolved = default_webui_pid_shim_path();
        match prev {
            Some(v) => std::env::set_var("AH_WEBUI_PID_FILE", v),
            None => std::env::remove_var("AH_WEBUI_PID_FILE"),
        }
        assert_eq!(resolved, target);
    }

    #[test]
    fn read_missing_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.pid");
        assert!(read_pid_file_opt(&path).unwrap().is_none());
    }

    #[test]
    fn is_pid_alive_for_self() {
        assert!(is_pid_alive(std::process::id()));
    }

    #[test]
    fn is_pid_alive_rejects_invalid_pid() {
        assert!(!is_pid_alive(u32::MAX - 1));
    }
}
