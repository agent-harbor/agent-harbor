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
use std::time::Duration;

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
    /// live work held it.
    requested_at: Arc<std::sync::Mutex<Option<std::time::Instant>>>,
}

impl ReplacementRequest {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask for a replacement at the first moment without live work.
    pub fn request(&self) {
        if let Ok(mut requested_at) = self.requested_at.lock() {
            requested_at.get_or_insert_with(std::time::Instant::now);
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
            .and_then(|requested_at| requested_at.map(|at| at.elapsed()))
            .unwrap_or_default()
    }

    /// Resolves after [`Self::request`] has been called (possibly before this
    /// future was created).
    pub async fn notified(&self) {
        self.notify.notified().await;
    }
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
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let mut child = Command::new(launcher)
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
