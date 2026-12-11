// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Containment of the paths a request names.
//!
//! The snapshots daemon runs as root, and any peer that can open its socket
//! names mount points (`MountAgentHarborFsFuse`), runtime directories and
//! socket paths (`MountAgentHarborFsInterposeWithHints`). The daemon used to
//! take them as given: `create_dir_all` then a symlink-following `chown` of
//! the mount point (so `mount_point: /etc` chowned `/etc` to the caller), and
//! for a socket hint of `/etc/shadow` it unlinked `/etc/shadow` and chowned and
//! chmodded `/etc` to 0770. One request was local root.
//!
//! Now every such path must lie strictly beneath the caller's **per-user
//! root**, `<base>/<uid>/`, a directory the daemon owns and only it creates
//! entries in. A root daemon's base is [`DEFAULT_USER_ROOT_BASE`]:
//! `/run/agentharborfsd-users` on Linux, `/var/run/agentharborfsd-users` on
//! macOS, whose sealed system volume has no `/run` to make (`/var/run` is
//! `/private/var/run`, root's and writable); [`USER_ROOT_ENV`] overrides it.
//! The base is a sibling of the daemon's socket directory
//! (`/run/agentharborfsd`), never inside it: a sandbox that is given the
//! socket's directory sees no per-user root, and a user who may not enter
//! the socket's directory (it is `0750` to the access group) can still reach
//! its own mount points. The base is `0711` (users pass through it, nobody
//! lists it), like the clone root `/run/agentharborfsd-clones`.
//! The daemon acts on these paths only through descriptors:
//!
//! - each component is resolved from the per-user root's descriptor with
//!   `openat2(2)` and `RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH`
//!   (<https://man7.org/linux/man-pages/man2/openat2.2.html>), so a symlink
//!   anywhere in the path, or an escape from the root, is refused (other
//!   platforms, and kernels before 5.6, walk single components with
//!   `O_NOFOLLOW`, which is the same for names that hold no `/` and no `..`);
//! - directories are made with `mkdirat(2)`, ownership and modes changed
//!   with `fchown(2)` / `fchmod(2)` on the opened directory, files written
//!   through `O_NOFOLLOW` descriptors, and stale sockets removed with
//!   `unlinkat(2)` only after `fstatat(AT_SYMLINK_NOFOLLOW)` shows a socket;
//! - every directory above the one handed to the caller belongs to the
//!   daemon and is writable by no group or other, so the caller can rename or
//!   replace nothing on the way to it; only the last directory (a mount
//!   point, a runtime directory, the directory of a socket) is the caller's;
//! - nothing that belongs to another uid is changed.
//!
//! The per-user root holds two kinds of entries (audit-mgr #569):
//!
//! ```text
//! <base>/                      the daemon's, 0755, written by no one else
//!   <uid>/                     the per-user root: the daemon's, 0755
//!     fuse-runtime/            reserved: the daemon's FUSE runtime files
//!                              (config, status, PID, log, tmpfs backstore)
//!     <anything else>/...      the caller's subtree: its mount points,
//!                              interpose runtime directories and sockets
//! ```
//!
//! The reserved names ([`FUSE_RUNTIME_DIR_NAME`]) are the daemon's alone. A
//! path a request names is refused when its first component below the
//! per-user root is one of them, compared without regard to ASCII case (so
//! `FUSE-Runtime` is refused on a case-insensitive volume too), and only the
//! daemon reaches them ([`UserRoot::contain_daemon_dir`]). Before, only the
//! directories above a path were checked, and those are the daemon's in
//! either case, so a mount point such as `<uid>/fuse-runtime/fs-config.json`
//! was made inside the daemon's runtime directory as a directory of the
//! caller's.
//!
//! Requests are refused before any of this runs (`server.rs`), so a refused
//! request creates, chowns, chmods and unlinks nothing.

use std::ffi::{CStr, CString};
use std::fmt;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// The base of the per-user roots of a root daemon on Linux: a sibling of
/// the socket directory `/run/agentharborfsd`, never inside it.
#[cfg(not(target_os = "macos"))]
pub const DEFAULT_USER_ROOT_BASE: &str = "/run/agentharborfsd-users";

/// The base of the per-user roots of a root daemon on macOS: `/run` cannot
/// be made on the sealed read-only system volume, so a base there failed
/// every FUSE and interpose mount. `/var/run` (`/private/var/run`) is
/// root's, writable, and cleared at boot like Linux's `/run`.
#[cfg(target_os = "macos")]
pub const DEFAULT_USER_ROOT_BASE: &str = "/var/run/agentharborfsd-users";

/// Overrides the base of the per-user roots (tests, development daemons).
pub const USER_ROOT_ENV: &str = "AGENTHARBORFSD_USER_ROOT";

/// Mode of a per-user root: the daemon's, entered by its user.
const USER_ROOT_MODE: libc::mode_t = 0o755;
/// Mode of a directory the daemon makes for a user beneath its root.
pub const PRIVATE_DIR_MODE: libc::mode_t = 0o700;

/// The base the per-user roots live under: [`USER_ROOT_ENV`] when set, else
/// [`DEFAULT_USER_ROOT_BASE`] for a root daemon, else the daemon user's
/// runtime directory (an unprivileged daemon cannot write the default).
pub fn user_root_base_from_env() -> PathBuf {
    let (euid, _) = effective_ids();
    user_root_base(
        std::env::var_os(USER_ROOT_ENV),
        euid,
        std::env::var_os("XDG_RUNTIME_DIR"),
    )
}

/// [`user_root_base_from_env`] for the given override, effective uid and
/// `XDG_RUNTIME_DIR`. An unprivileged daemon without `XDG_RUNTIME_DIR` uses
/// `/run/user/<uid>` on Linux and [`private_tmp_base`] on macOS (there is no
/// `/run` there).
fn user_root_base(
    override_base: Option<std::ffi::OsString>,
    euid: u32,
    xdg_runtime_dir: Option<std::ffi::OsString>,
) -> PathBuf {
    if let Some(base) = override_base.filter(|value| !value.is_empty()) {
        return PathBuf::from(base);
    }
    if euid == 0 {
        return PathBuf::from(DEFAULT_USER_ROOT_BASE);
    }
    let runtime_dir = xdg_runtime_dir.filter(|value| !value.is_empty()).map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let Some(runtime_dir) = runtime_dir else {
        return private_tmp_base(euid);
    };
    #[cfg(not(target_os = "macos"))]
    let runtime_dir = runtime_dir.unwrap_or_else(|| PathBuf::from(format!("/run/user/{euid}")));
    // A sibling of the user daemon's socket directory
    // (`<runtime dir>/agentharborfsd`), never inside it.
    runtime_dir.join("agentharborfsd-users")
}

/// The base of an unprivileged macOS daemon without `XDG_RUNTIME_DIR`:
/// `/tmp/ahfsd-<uid>`, short enough that an interpose socket
/// `<base>/<uid>/interpose-sessions/<pid>-<n>-<8 hex>/agentharborfs.sock`
/// stays within macOS's 104-byte `sun_path` (`$TMPDIR`, under
/// `/var/folders/…/T/`, did not). It lies in the shared `/tmp`, so
/// [`UserRoot::open`] makes it `0700` and refuses one that is another user's,
/// a symlink, or writable by a group or other.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn private_tmp_base(euid: u32) -> PathBuf {
    PathBuf::from(format!("/tmp/ahfsd-{euid}"))
}

fn effective_ids() -> (u32, u32) {
    // SAFETY: geteuid and getegid have no preconditions and cannot fail.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

/// The directory a FUSE mount of a requester other than the daemon's own
/// user keeps its runtime files in, in that requester's per-user root
/// (`fuse_manager`). Reserved: no path a request names lies in it.
pub const FUSE_RUNTIME_DIR_NAME: &str = "fuse-runtime";

/// The names in a per-user root that are the daemon's own (see the module
/// documentation). Every directory the daemon keeps for itself there is
/// named here.
pub const DAEMON_DIR_NAMES: &[&str] = &[FUSE_RUNTIME_DIR_NAME];

/// Whether `name`, a component directly below a per-user root, is one of
/// [`DAEMON_DIR_NAMES`], whatever its ASCII case.
fn is_daemon_dir_name(name: &[u8]) -> bool {
    DAEMON_DIR_NAMES
        .iter()
        .any(|reserved| reserved.as_bytes().eq_ignore_ascii_case(name))
}

/// Why a path was refused, or why acting on it failed.
#[derive(Debug)]
pub enum ContainError {
    /// The path is not strictly beneath the caller's per-user root, is not
    /// absolute, or holds `.`/`..` components.
    Outside {
        what: &'static str,
        path: PathBuf,
        root: PathBuf,
    },
    /// The path lies in a directory the daemon keeps for itself in the
    /// per-user root ([`DAEMON_DIR_NAMES`]).
    Reserved {
        what: &'static str,
        path: PathBuf,
        root: PathBuf,
    },
    /// A component is a symlink, or not a directory where one is needed.
    Symlink {
        what: &'static str,
        path: PathBuf,
        error: io::Error,
    },
    /// A component belongs to another uid.
    Foreign {
        what: &'static str,
        path: PathBuf,
        owner: u32,
        uid: u32,
    },
    /// Something exists at the path that the daemon must not replace.
    Occupied {
        what: &'static str,
        path: PathBuf,
        detail: &'static str,
    },
    /// Any other I/O failure.
    Io {
        what: &'static str,
        path: PathBuf,
        error: io::Error,
    },
}

impl fmt::Display for ContainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContainError::Outside { what, path, root } => write!(
                f,
                "{what} {} refused: it must be an absolute path strictly under the per-user \
                 root {} (no '.' or '..' components)",
                path.display(),
                root.display()
            ),
            ContainError::Reserved { what, path, root } => write!(
                f,
                "{what} {} refused: it lies in a directory the daemon keeps for itself in the \
                 per-user root {} ({}); a caller's path never does",
                path.display(),
                root.display(),
                DAEMON_DIR_NAMES.join(", ")
            ),
            ContainError::Symlink { what, path, error } => write!(
                f,
                "{what} {} refused: a component is a symlink or not a directory ({error}); \
                 paths under the per-user root are resolved without following symlinks",
                path.display()
            ),
            ContainError::Foreign {
                what,
                path,
                owner,
                uid,
            } => write!(
                f,
                "{what} {} refused: a component belongs to uid {owner}, not to uid {uid}; under \
                 the per-user root only the daemon's directories lead to the caller's",
                path.display()
            ),
            ContainError::Occupied { what, path, detail } => write!(
                f,
                "{what} {} refused under the per-user root: {detail}",
                path.display()
            ),
            ContainError::Io { what, path, error } => {
                write!(f, "{what} {}: {error}", path.display())
            }
        }
    }
}

impl std::error::Error for ContainError {}

impl From<ContainError> for io::Error {
    fn from(error: ContainError) -> Self {
        let kind = match &error {
            ContainError::Io { error, .. } => error.kind(),
            _ => io::ErrorKind::PermissionDenied,
        };
        io::Error::new(kind, error.to_string())
    }
}

fn cvt(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

fn fstat(fd: BorrowedFd<'_>) -> io::Result<libc::stat> {
    // SAFETY: an all-zero `stat` is a valid out-parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is live and `st` is writable.
    cvt(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) })?;
    Ok(st)
}

fn fstatat_nofollow(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<libc::stat> {
    // SAFETY: an all-zero `stat` is a valid out-parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir` is live and `name` is NUL-terminated.
    cvt(unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    })?;
    Ok(st)
}

fn is_dir(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFDIR
}

/// Open the single component `name` beneath `dir` without following a
/// symlink: `openat2(RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH)` on Linux,
/// `openat(O_NOFOLLOW)` elsewhere or when the kernel predates `openat2`.
pub fn open_beneath(dir: BorrowedFd<'_>, name: &CStr, flags: libc::c_int) -> io::Result<OwnedFd> {
    open_beneath_with(dir, name, flags, false)
}

/// [`open_beneath`] that, with `same_mount`, also refuses to cross into
/// another mount (`RESOLVE_NO_XDEV`, failing with `EXDEV`) on Linux. The
/// `O_NOFOLLOW` fallback cannot tell; its callers compare `st_dev`.
fn open_beneath_with(
    dir: BorrowedFd<'_>,
    name: &CStr,
    flags: libc::c_int,
    same_mount: bool,
) -> io::Result<OwnedFd> {
    #[cfg(not(target_os = "linux"))]
    let _ = same_mount;
    #[cfg(target_os = "linux")]
    {
        // SAFETY: an all-zero `open_how` is valid; the fields are set below.
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        how.flags = (flags | libc::O_CLOEXEC) as u64;
        how.resolve =
            libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_BENEATH | libc::RESOLVE_NO_MAGICLINKS;
        if same_mount {
            how.resolve |= libc::RESOLVE_NO_XDEV;
        }
        // SAFETY: `dir` is live, `name` NUL-terminated, `how` initialised
        // and its size passed; the result is a new descriptor or -1.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                dir.as_raw_fd(),
                name.as_ptr(),
                &how as *const libc::open_how,
                std::mem::size_of::<libc::open_how>(),
            )
        };
        if fd >= 0 {
            // SAFETY: openat2 returned a new descriptor that nothing owns.
            return Ok(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) });
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ENOSYS) {
            return Err(error);
        }
    }
    // SAFETY: `dir` is live and `name` NUL-terminated; the result is new.
    let fd = cvt(unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    })?;
    // SAFETY: openat returned a new descriptor that nothing owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn open_dir_beneath(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<OwnedFd> {
    open_beneath(dir, name, libc::O_RDONLY | libc::O_DIRECTORY)
}

/// [`open_dir_beneath`] that never crosses into another mount on Linux
/// (`EXDEV`): for the walk below a per-user root, which also compares
/// `st_dev` with the root's on every platform.
fn open_dir_same_mount(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<OwnedFd> {
    open_beneath_with(dir, name, libc::O_RDONLY | libc::O_DIRECTORY, true)
}

/// Why a directory under a per-user root on another filesystem is refused.
const ANCESTOR_MOUNT_DETAIL: &str = "a directory above it is a mount point (another filesystem \
     than the per-user root); a caller's own mount could answer for it";
/// Why a caller's directory that is already a mount point is refused.
const LEAF_MOUNT_DETAIL: &str = "it is already a mount point (another filesystem than the \
     per-user root); nothing is mounted over a caller's mount";

/// `fchown` then `fchmod` the inode behind `fd`.
pub fn fchown_fchmod(fd: BorrowedFd<'_>, uid: u32, gid: u32, mode: libc::mode_t) -> io::Result<()> {
    // SAFETY: `fd` is a live descriptor.
    cvt(unsafe { libc::fchown(fd.as_raw_fd(), uid, gid) })?;
    // SAFETY: as above.
    cvt(unsafe { libc::fchmod(fd.as_raw_fd(), mode) })?;
    Ok(())
}

/// The components of `path` below `root`, refusing a path that is not
/// absolute, holds `.` or `..` (or an empty name), or does not lie strictly
/// beneath `root`. Opens nothing, so a request can be refused before the
/// daemon touches the filesystem.
pub fn contain_lexically(
    root: &Path,
    what: &'static str,
    path: &Path,
) -> Result<Vec<CString>, ContainError> {
    let outside = || ContainError::Outside {
        what,
        path: path.to_path_buf(),
        root: root.to_path_buf(),
    };
    if !path.is_absolute() {
        return Err(outside());
    }
    // `Path::components` folds `//` and drops inner `.`; reject anything but
    // normal names after the root so the check and the walk agree.
    let raw = path.as_os_str().as_bytes();
    if raw.split(|byte| *byte == b'/').any(|part| part == b"." || part == b"..") {
        return Err(outside());
    }
    let relative = path.strip_prefix(root).map_err(|_| outside())?;
    let mut components = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(name) => {
                components.push(CString::new(name.as_bytes()).map_err(|_| outside())?)
            }
            _ => return Err(outside()),
        }
    }
    if components.is_empty() {
        return Err(outside());
    }
    Ok(components)
}

/// The per-user root of one uid: `<base>/<uid>`, owned by the daemon, and a
/// descriptor of it every contained path is resolved from.
#[derive(Clone)]
pub struct UserRoot {
    path: PathBuf,
    fd: Arc<OwnedFd>,
    /// The filesystem of the per-user root: every directory a contained path
    /// walks must be on it, so no mount (a caller's FUSE server, say) answers
    /// for one.
    dev: libc::dev_t,
    uid: u32,
    gid: u32,
}

impl fmt::Debug for UserRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserRoot")
            .field("path", &self.path)
            .field("uid", &self.uid)
            .field("gid", &self.gid)
            .finish()
    }
}

impl UserRoot {
    /// Open the per-user root of `uid` under `base`, making the base and the
    /// root when missing. The base must be a directory of the daemon's user
    /// that no group or other may write; the root is made by the daemon
    /// (mode 0755) and an existing one must be the daemon's too, so no user
    /// can have planted anything in it.
    pub fn open(base: &Path, uid: u32, gid: u32) -> Result<Self, ContainError> {
        const WHAT: &str = "per-user root";
        let io_err = |path: &Path, error: io::Error| ContainError::Io {
            what: WHAT,
            path: path.to_path_buf(),
            error,
        };
        if !base.is_absolute() {
            return Err(ContainError::Outside {
                what: WHAT,
                path: base.to_path_buf(),
                root: base.to_path_buf(),
            });
        }
        let (euid, egid) = effective_ids();
        // A root daemon's base is passed through by every user it serves and
        // listed by none (`0711`); a non-root daemon's is its own user's
        // alone, made private (one in the shared `/tmp` must not be listable
        // by others).
        let base_mode: u32 = if euid == 0 { 0o711 } else { 0o700 };
        match std::fs::DirBuilder::new().recursive(true).mode(base_mode).create(base) {
            Ok(()) => {}
            Err(error) => return Err(io_err(base, error)),
        }
        let c_base = CString::new(base.as_os_str().as_bytes()).map_err(|_| {
            io_err(
                base,
                io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in path"),
            )
        })?;
        // SAFETY: `c_base` is NUL-terminated; the descriptor is new.
        let base_fd = cvt(unsafe {
            libc::open(
                c_base.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        })
        .map_err(|error| ContainError::Symlink {
            what: WHAT,
            path: base.to_path_buf(),
            error,
        })?;
        // SAFETY: `base_fd` was just opened and is owned by nothing else.
        let base_fd = unsafe { OwnedFd::from_raw_fd(base_fd) };
        let st = fstat(base_fd.as_fd()).map_err(|error| io_err(base, error))?;
        if st.st_uid != euid || st.st_mode & 0o022 != 0 {
            return Err(ContainError::Occupied {
                what: WHAT,
                path: base.to_path_buf(),
                detail: "the base of the per-user roots must belong to the daemon's user and \
                         be writable by no group or other",
            });
        }
        // The base gets exactly its mode, whatever the umask made of it or
        // an earlier daemon left: a root daemon's is passed through by the
        // users it serves (0711; a umask-reduced 0700 would lock them all
        // out), a non-root daemon's is its user's alone (0700). Set through
        // the descriptor just checked to be the daemon's.
        // SAFETY: `base_fd` is a live descriptor of a directory the daemon
        // owns.
        cvt(unsafe { libc::fchmod(base_fd.as_raw_fd(), base_mode as libc::mode_t) })
            .map_err(|error| io_err(base, error))?;

        let path = base.join(uid.to_string());
        let name = CString::new(uid.to_string()).expect("a decimal uid holds no NUL byte");
        // SAFETY: `base_fd` is live and `name` NUL-terminated.
        if unsafe { libc::mkdirat(base_fd.as_raw_fd(), name.as_ptr(), USER_ROOT_MODE) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EEXIST) {
                return Err(io_err(&path, error));
            }
        }
        // Not across a mount (`EXDEV`): the root's filesystem is the one
        // every contained path must stay on.
        let fd =
            open_dir_same_mount(base_fd.as_fd(), &name).map_err(|error| ContainError::Symlink {
                what: WHAT,
                path: path.clone(),
                error,
            })?;
        let st = fstat(fd.as_fd()).map_err(|error| io_err(&path, error))?;
        if st.st_uid != euid {
            return Err(ContainError::Foreign {
                what: WHAT,
                path,
                owner: st.st_uid,
                uid: euid,
            });
        }
        fchown_fchmod(fd.as_fd(), euid, egid, USER_ROOT_MODE)
            .map_err(|error| io_err(&path, error))?;
        Ok(Self {
            path,
            fd: Arc::new(fd),
            dev: st.st_dev,
            uid,
            gid,
        })
    }

    /// A root at `dir` itself, neither made nor checked: for tests that
    /// drive a manager directly with paths under a temporary directory.
    #[cfg(test)]
    pub fn at_unchecked(dir: &Path, uid: u32, gid: u32) -> Self {
        let c_dir = CString::new(dir.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_dir` is NUL-terminated; the descriptor is new.
        let fd = unsafe {
            libc::open(
                c_dir.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        assert!(fd >= 0, "open test root {}", dir.display());
        // SAFETY: `fd` was just opened and is owned by nothing else.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let dev = fstat(fd.as_fd()).expect("stat test root").st_dev;
        Self {
            path: dir.to_path_buf(),
            fd: Arc::new(fd),
            dev,
            uid,
            gid,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Contain `path`, which names `what`: it must be absolute, hold only
    /// normal components, lie strictly beneath this root, and not lie in a
    /// directory the daemon keeps for itself there ([`DAEMON_DIR_NAMES`]).
    /// Purely lexical; [`ContainedPath::check`] resolves what exists of it.
    pub fn contain(&self, what: &'static str, path: &Path) -> Result<ContainedPath, ContainError> {
        let components = contain_lexically(&self.path, what, path)?;
        if is_daemon_dir_name(components[0].as_bytes()) {
            return Err(ContainError::Reserved {
                what,
                path: path.to_path_buf(),
                root: self.path.clone(),
            });
        }
        Ok(ContainedPath {
            root: self.clone(),
            what,
            path: path.to_path_buf(),
            components,
        })
    }

    /// The directory `name` the daemon keeps for itself in this root, one of
    /// [`DAEMON_DIR_NAMES`], which [`Self::contain`] refuses to callers. Make
    /// it with [`ContainedPath::ensure_daemon_dir`].
    pub fn contain_daemon_dir(
        &self,
        what: &'static str,
        name: &str,
    ) -> Result<ContainedPath, ContainError> {
        let path = self.path.join(name);
        let components = contain_lexically(&self.path, what, &path)?;
        if components.len() != 1 || !DAEMON_DIR_NAMES.contains(&name) {
            return Err(ContainError::Outside {
                what,
                path,
                root: self.path.clone(),
            });
        }
        Ok(ContainedPath {
            root: self.clone(),
            what,
            path,
            components,
        })
    }

    /// Contain a path given as request bytes (UTF-8, as every client sends).
    pub fn contain_bytes(
        &self,
        what: &'static str,
        bytes: &[u8],
    ) -> Result<ContainedPath, ContainError> {
        let text = std::str::from_utf8(bytes).map_err(|_| ContainError::Outside {
            what,
            path: PathBuf::from(String::from_utf8_lossy(bytes).into_owned()),
            root: self.path.clone(),
        })?;
        self.contain(what, Path::new(text))
    }
}

/// A path strictly beneath a [`UserRoot`], kept as its components so every
/// action resolves it again from the root's descriptor.
#[derive(Clone, Debug)]
pub struct ContainedPath {
    root: UserRoot,
    what: &'static str,
    path: PathBuf,
    components: Vec<CString>,
}

impl ContainedPath {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn root(&self) -> &UserRoot {
        &self.root
    }

    /// The last component.
    pub fn leaf(&self) -> &CStr {
        self.components.last().expect("a contained path has a component")
    }

    /// The directory that holds the last component, contained the same way.
    /// Refused when that directory would be the per-user root itself, which
    /// the caller may not write: a socket lives in a directory of its own.
    pub fn parent(&self) -> Result<ContainedPath, ContainError> {
        if self.components.len() < 2 {
            return Err(ContainError::Outside {
                what: self.what,
                path: self.path.clone(),
                root: self.root.path.clone(),
            });
        }
        Ok(ContainedPath {
            root: self.root.clone(),
            what: self.what,
            path: self.path.parent().map(Path::to_path_buf).unwrap_or_default(),
            components: self.components[..self.components.len() - 1].to_vec(),
        })
    }

    fn symlink(&self, error: io::Error) -> ContainError {
        ContainError::Symlink {
            what: self.what,
            path: self.path.clone(),
            error,
        }
    }

    fn io(&self, error: io::Error) -> ContainError {
        ContainError::Io {
            what: self.what,
            path: self.path.clone(),
            error,
        }
    }

    fn foreign(&self, owner: u32, uid: u32) -> ContainError {
        ContainError::Foreign {
            what: self.what,
            path: self.path.clone(),
            owner,
            uid,
        }
    }

    /// A directory above the caller's: the daemon's, and writable by no
    /// group or other, so the caller can neither rename nor replace what is
    /// in it.
    fn check_ancestor(&self, st: &libc::stat) -> Result<(), ContainError> {
        let (euid, _) = effective_ids();
        if !is_dir(st) {
            return Err(self.symlink(io::Error::from_raw_os_error(libc::ENOTDIR)));
        }
        // Before the owner: a mount answers for its own root, so a caller's
        // FUSE server can report root's uid and mode 0755 for it.
        self.check_same_filesystem(st, ANCESTOR_MOUNT_DETAIL)?;
        if st.st_uid != euid {
            return Err(self.foreign(st.st_uid, euid));
        }
        if st.st_mode & 0o022 != 0 {
            return Err(ContainError::Occupied {
                what: self.what,
                path: self.path.clone(),
                detail: "a directory above it may be written by a group or other",
            });
        }
        Ok(())
    }

    /// Refuse `st` (a directory resolved under the per-user root) when it is
    /// on another filesystem than the root: a mount point, which whoever
    /// mounted it answers for (audit review: a caller's FUSE server mounted
    /// on its own mount point reported root's directory there, and a symlink
    /// to `/etc` below it).
    fn check_same_filesystem(
        &self,
        st: &libc::stat,
        detail: &'static str,
    ) -> Result<(), ContainError> {
        if st.st_dev != self.root.dev {
            return Err(ContainError::Occupied {
                what: self.what,
                path: self.path.clone(),
                detail,
            });
        }
        Ok(())
    }

    /// The refusal of a walk that `RESOLVE_NO_XDEV` stopped at a mount.
    fn crossed_mount(&self, error: io::Error, detail: &'static str) -> ContainError {
        if error.raw_os_error() == Some(libc::EXDEV) {
            ContainError::Occupied {
                what: self.what,
                path: self.path.clone(),
                detail,
            }
        } else {
            self.symlink(error)
        }
    }

    /// Check again, without making anything, that every directory above the
    /// last component is still the daemon's and on the per-user root's
    /// filesystem: before the daemon acts on the path by name (an unmount),
    /// which resolves it again.
    pub fn check_ancestors(&self) -> Result<(), ContainError> {
        self.walk_ancestors(self.components.len() - 1, false).map(drop)
    }

    /// Walk the directories above the component at `upto` from the root's
    /// descriptor, each checked by [`Self::check_ancestor`]. With `make`, a
    /// missing one is made as the daemon's (mode 0755); without it, `None`
    /// says one is missing.
    fn walk_ancestors(&self, upto: usize, make: bool) -> Result<Option<OwnedFd>, ContainError> {
        let mut current: OwnedFd =
            self.root.fd.as_fd().try_clone_to_owned().map_err(|error| self.io(error))?;
        for name in &self.components[..upto] {
            let mut made = false;
            if make {
                // SAFETY: `current` is live and `name` NUL-terminated.
                made = unsafe { libc::mkdirat(current.as_raw_fd(), name.as_ptr(), USER_ROOT_MODE) }
                    == 0;
                if !made {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::EEXIST) {
                        return Err(self.io(error));
                    }
                }
            }
            let next = match open_dir_same_mount(current.as_fd(), name) {
                Ok(fd) => fd,
                Err(error) if !make && error.raw_os_error() == Some(libc::ENOENT) => {
                    return Ok(None);
                }
                Err(error) => return Err(self.crossed_mount(error, ANCESTOR_MOUNT_DETAIL)),
            };
            if made {
                // mkdirat applied the umask; state the mode exactly.
                // SAFETY: `next` is live.
                cvt(unsafe { libc::fchmod(next.as_raw_fd(), USER_ROOT_MODE) })
                    .map_err(|error| self.io(error))?;
            }
            self.check_ancestor(&fstat(next.as_fd()).map_err(|error| self.io(error))?)?;
            current = next;
        }
        Ok(Some(current))
    }

    /// Resolve the part of the path that exists, refusing a symlink, a
    /// directory above the last component that is not the daemon's (or that
    /// others may write), or a last component of another uid. Changes
    /// nothing; the actions below check all of it again on descriptors.
    pub fn check(&self) -> Result<(), ContainError> {
        let last = self.components.len() - 1;
        let Some(parent) = self.walk_ancestors(last, false)? else {
            return Ok(());
        };
        let st = match fstatat_nofollow(parent.as_fd(), &self.components[last]) {
            Ok(st) => st,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(()),
            // A FUSE mount the daemon may not enter (no allow_root) answers
            // EACCES; the descriptor walk of the action decides about it.
            Err(error) if error.raw_os_error() == Some(libc::EACCES) => return Ok(()),
            Err(error) => return Err(self.io(error)),
        };
        if st.st_mode & libc::S_IFMT == libc::S_IFLNK {
            return Err(self.symlink(io::Error::from_raw_os_error(libc::ELOOP)));
        }
        if st.st_uid != self.root.uid {
            return Err(self.foreign(st.st_uid, self.root.uid));
        }
        Ok(())
    }

    /// [`Self::check`] for a path that names an entry (a socket) in a
    /// directory of the caller's: the directory is checked as the caller's,
    /// and the entry, when present, must be neither a symlink nor a directory,
    /// and must be the caller's or the daemon's.
    pub fn check_entry(&self) -> Result<(), ContainError> {
        let parent = self.parent()?;
        parent.check()?;
        let last = parent.components.len() - 1;
        let Some(above) = parent.walk_ancestors(last, false)? else {
            return Ok(());
        };
        let dir = match open_dir_beneath(above.as_fd(), &parent.components[last]) {
            Ok(fd) => fd,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(()),
            Err(error) => return Err(self.symlink(error)),
        };
        let st = match fstatat_nofollow(dir.as_fd(), self.leaf()) {
            Ok(st) => st,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(()),
            Err(error) => return Err(self.io(error)),
        };
        if st.st_mode & libc::S_IFMT == libc::S_IFLNK {
            return Err(self.symlink(io::Error::from_raw_os_error(libc::ELOOP)));
        }
        if is_dir(&st) {
            return Err(ContainError::Occupied {
                what: self.what,
                path: self.path.clone(),
                detail: "a directory is there",
            });
        }
        let (euid, _) = effective_ids();
        if st.st_uid != self.root.uid && st.st_uid != euid {
            return Err(self.foreign(st.st_uid, self.root.uid));
        }
        Ok(())
    }

    /// Make the whole path a directory of the root's uid with `mode` and open
    /// it: the directories above it are the daemon's (made with mode 0755
    /// when missing); the last one is made and given to the uid, or must
    /// already be the uid's.
    pub fn ensure_dir(&self, mode: libc::mode_t) -> Result<OwnedFd, ContainError> {
        let last = self.components.len() - 1;
        let parent =
            self.walk_ancestors(last, true)?.expect("walk_ancestors makes what is missing");
        let name = &self.components[last];
        // SAFETY: `parent` is live and `name` NUL-terminated.
        let made =
            unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), PRIVATE_DIR_MODE) } == 0;
        if !made {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EEXIST) {
                return Err(self.io(error));
            }
        }
        let dir = open_dir_same_mount(parent.as_fd(), name)
            .map_err(|error| self.crossed_mount(error, LEAF_MOUNT_DETAIL))?;
        let st = fstat(dir.as_fd()).map_err(|error| self.io(error))?;
        // Checked here, right before the daemon chowns it and the host
        // mounts on it: a caller's own mount there is never chowned or
        // mounted over.
        self.check_same_filesystem(&st, LEAF_MOUNT_DETAIL)?;
        if !made && st.st_uid != self.root.uid {
            return Err(self.foreign(st.st_uid, self.root.uid));
        }
        fchown_fchmod(dir.as_fd(), self.root.uid, self.root.gid, mode)
            .map_err(|error| self.io(error))?;
        Ok(dir)
    }

    /// Make the whole path a directory of the daemon (mode 0755, every
    /// component checked like the ones above a caller's directory) and open
    /// it: for state the daemon keeps per user and the caller only reads.
    pub fn ensure_daemon_dir(&self) -> Result<OwnedFd, ContainError> {
        Ok(self
            .walk_ancestors(self.components.len(), true)?
            .expect("walk_ancestors makes what is missing"))
    }

    /// Remove what a previous session left at this path in `parent` (the
    /// directory [`Self::parent`] names, opened): a socket or file of the
    /// root's uid or the daemon's, or a symlink, which `unlinkat` removes as
    /// the link. A directory, or an entry of another uid, is refused.
    pub fn remove_stale_entry(&self, parent: BorrowedFd<'_>) -> Result<(), ContainError> {
        let leaf = self.leaf();
        let st = match fstatat_nofollow(parent, leaf) {
            Ok(st) => st,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(()),
            Err(error) => return Err(self.io(error)),
        };
        if is_dir(&st) {
            return Err(ContainError::Occupied {
                what: self.what,
                path: self.path.clone(),
                detail: "a directory is there; it is never removed",
            });
        }
        let (euid, _) = effective_ids();
        if st.st_uid != self.root.uid && st.st_uid != euid {
            return Err(self.foreign(st.st_uid, self.root.uid));
        }
        // SAFETY: `parent` is live and `leaf` NUL-terminated; unlinkat
        // removes the directory entry itself and follows nothing.
        match cvt(unsafe { libc::unlinkat(parent.as_raw_fd(), leaf.as_ptr(), 0) }) {
            Ok(_) => Ok(()),
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => Ok(()),
            Err(error) => Err(self.io(error)),
        }
    }
}

/// Whether `st` is a socket the daemon may give to `uid`: a socket, with no
/// other hard link, of `uid` or of the daemon. A caller who owns the
/// directory can hard-link any socket on its filesystem in at the name (a
/// root-owned one included, where nothing like Linux's
/// `fs.protected_hardlinks` stops it), and a chown of the name would give
/// that socket away; a link elsewhere shows as a second link.
fn check_socket_to_give(st: &libc::stat, uid: u32) -> io::Result<()> {
    if st.st_mode & libc::S_IFMT != libc::S_IFSOCK {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the interpose socket path does not hold a socket",
        ));
    }
    if st.st_nlink != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "the interpose socket has {} links; a socket linked from elsewhere is not given",
                st.st_nlink
            ),
        ));
    }
    let (euid, _) = effective_ids();
    if st.st_uid != uid && st.st_uid != euid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "the interpose socket belongs to uid {}, neither to uid {uid} nor to the daemon",
                st.st_uid
            ),
        ));
    }
    Ok(())
}

/// Give the socket `name` in `parent` to `uid:gid` with `mode`, acting on
/// the socket inode itself (never through a symlink planted in its place)
/// and only on a socket [`check_socket_to_give`] accepts, before and after.
pub fn give_socket_at(
    parent: BorrowedFd<'_>,
    name: &CStr,
    uid: u32,
    gid: u32,
    mode: libc::mode_t,
) -> io::Result<()> {
    let st = fstatat_nofollow(parent, name)?;
    check_socket_to_give(&st, uid)?;
    #[cfg(target_os = "linux")]
    {
        // An `O_PATH | O_NOFOLLOW` descriptor names the socket inode itself.
        // SAFETY: `parent` is live and `name` NUL-terminated.
        let fd = cvt(unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        })?;
        // SAFETY: openat returned a new descriptor that nothing owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let opened = fstat(fd.as_fd())?;
        if opened.st_dev != st.st_dev || opened.st_ino != st.st_ino {
            return Err(io::Error::other(
                "the interpose socket changed while it was given",
            ));
        }
        // The inode the descriptor holds, checked again: what is changed
        // below is exactly this one.
        check_socket_to_give(&opened, uid)?;
        let empty = c"";
        // SAFETY: `fd` is live; AT_EMPTY_PATH acts on `fd` itself.
        cvt(unsafe {
            libc::fchownat(
                fd.as_raw_fd(),
                empty.as_ptr(),
                uid,
                gid,
                libc::AT_EMPTY_PATH,
            )
        })?;
        // `fchmod` refuses `O_PATH` descriptors; the descriptor's magic link
        // reaches the same inode (what glibc's `fchmodat(AT_SYMLINK_NOFOLLOW)`
        // does).
        let proc_path = CString::new(format!("/proc/self/fd/{}", fd.as_raw_fd()))
            .expect("a decimal descriptor holds no NUL byte");
        // SAFETY: `proc_path` is NUL-terminated.
        cvt(unsafe { libc::chmod(proc_path.as_ptr(), mode) })?;
        check_socket_to_give(&fstat(fd.as_fd())?, uid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        // No `O_PATH` here: the name is changed with AT_SYMLINK_NOFOLLOW and
        // checked again afterwards to be the same single-link socket.
        // SAFETY: `parent` is live and `name` NUL-terminated.
        cvt(unsafe {
            libc::fchownat(
                parent.as_raw_fd(),
                name.as_ptr(),
                uid,
                gid,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })?;
        // SAFETY: as above; macOS honours AT_SYMLINK_NOFOLLOW here.
        cvt(unsafe {
            libc::fchmodat(
                parent.as_raw_fd(),
                name.as_ptr(),
                mode,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })?;
        let after = fstatat_nofollow(parent, name)?;
        if after.st_dev != st.st_dev || after.st_ino != st.st_ino {
            return Err(io::Error::other(
                "the interpose socket changed while it was given",
            ));
        }
        check_socket_to_give(&after, uid)
    }
}

/// Open the regular file `name` in `dir` for writing (made with `mode` when
/// missing, `extra_flags` added) and check it is a private regular file of
/// `uid` or of the daemon: one link, not a FIFO or device. A symlink there
/// is refused (`O_NOFOLLOW`), and a FIFO fails instead of blocking
/// (`O_NONBLOCK`), so the daemon never writes through a link to a file
/// elsewhere. Nothing is truncated before the checks.
fn open_private_file_at(
    dir: BorrowedFd<'_>,
    name: &CStr,
    extra_flags: libc::c_int,
    uid: u32,
    mode: libc::mode_t,
) -> io::Result<OwnedFd> {
    // SAFETY: `dir` is live and `name` NUL-terminated; the flags hold no
    // O_TRUNC.
    let fd = cvt(unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY
                | libc::O_CREAT
                | libc::O_NOFOLLOW
                | libc::O_CLOEXEC
                | libc::O_NONBLOCK
                | extra_flags,
            mode as libc::c_uint,
        )
    })?;
    // SAFETY: openat returned a new descriptor that nothing owns.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let st = fstat(fd.as_fd())?;
    let (euid, _) = effective_ids();
    if st.st_mode & libc::S_IFMT != libc::S_IFREG
        || st.st_nlink != 1
        || (st.st_uid != uid && st.st_uid != euid)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is not a private regular file of uid {uid}; it is not written",
                name.to_string_lossy()
            ),
        ));
    }
    Ok(fd)
}

/// Write `bytes` to the regular file `name` in `dir` (made if missing) and
/// give it to `uid:gid` with `mode`. A symlink there is refused
/// (`O_NOFOLLOW`), and so is a file of another uid or with other links, so
/// the daemon never writes through a link to a file elsewhere.
pub fn write_file_at(
    dir: BorrowedFd<'_>,
    name: &CStr,
    bytes: &[u8],
    uid: u32,
    gid: u32,
    mode: libc::mode_t,
) -> io::Result<()> {
    use std::io::Write;
    let fd = open_private_file_at(dir, name, 0, uid, mode)?;
    // SAFETY: `fd` is a live, writable regular file.
    cvt(unsafe { libc::ftruncate(fd.as_raw_fd(), 0) })?;
    let mut file = std::fs::File::from(fd);
    file.write_all(bytes)?;
    fchown_fchmod(file.as_fd(), uid, gid, mode)
}

/// Open the regular file `name` in `dir` (made if missing) for appending,
/// with the checks of [`write_file_at`], and give it to `uid:gid` with
/// `mode`: a log the daemon hands a child as its stdout and stderr.
pub fn append_file_at(
    dir: BorrowedFd<'_>,
    name: &CStr,
    uid: u32,
    gid: u32,
    mode: libc::mode_t,
) -> io::Result<std::fs::File> {
    let fd = open_private_file_at(dir, name, libc::O_APPEND, uid, mode)?;
    fchown_fchmod(fd.as_fd(), uid, gid, mode)?;
    Ok(std::fs::File::from(fd))
}

/// Open the directory `path`, which the daemon's own configuration names,
/// as one of the daemon's: not through a symlink in its last component
/// (`O_NOFOLLOW`; the operator chose the components above it), owned by the
/// daemon's uid, and written by no one else. With `fix_mode`, a directory
/// the daemon owns is made exactly `fix_mode` through the descriptor (a
/// permissive umask may have made it group-writable); without it, a
/// group- or other-writable one is refused. A directory of another uid is
/// always refused: what the daemon writes or mounts in it could be
/// redirected by an entry its owner planted.
pub fn open_daemon_dir(path: &Path, fix_mode: Option<libc::mode_t>) -> io::Result<OwnedFd> {
    let dir = open_dir_nofollow(path)?;
    let st = fstat(dir.as_fd())?;
    let (euid, _) = effective_ids();
    if st.st_uid != euid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "it belongs to uid {}, not to the daemon's uid {euid}",
                st.st_uid
            ),
        ));
    }
    match fix_mode {
        Some(mode) => {
            // SAFETY: `dir` is a live descriptor of a directory the daemon
            // owns.
            cvt(unsafe { libc::fchmod(dir.as_raw_fd(), mode) })?;
        }
        None if st.st_mode & 0o022 != 0 => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "its mode {:o} lets group or others write to it",
                    st.st_mode & 0o7777
                ),
            ));
        }
        None => {}
    }
    Ok(dir)
}

/// Make the directory `name` in `dir` (a directory of the caller's) when
/// missing, open it without following a symlink, and give it to `uid:gid`
/// with `mode`. An existing one must be `uid`'s or the daemon's.
pub fn make_dir_at(
    dir: BorrowedFd<'_>,
    name: &CStr,
    uid: u32,
    gid: u32,
    mode: libc::mode_t,
) -> io::Result<OwnedFd> {
    // SAFETY: `dir` is live and `name` NUL-terminated.
    if unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), PRIVATE_DIR_MODE) } != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EEXIST) {
            return Err(error);
        }
    }
    let opened = open_dir_beneath(dir, name)?;
    let st = fstat(opened.as_fd())?;
    let (euid, _) = effective_ids();
    if st.st_uid != uid && st.st_uid != euid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} belongs to uid {}, not to uid {uid}",
                name.to_string_lossy(),
                st.st_uid
            ),
        ));
    }
    fchown_fchmod(opened.as_fd(), uid, gid, mode)?;
    Ok(opened)
}

/// Open the directory `path` without following a symlink in its last
/// component (`O_NOFOLLOW`), for a path whose other components the caller
/// cannot change.
pub fn open_dir_nofollow(path: &Path) -> io::Result<OwnedFd> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in path"))?;
    // SAFETY: `c_path` is NUL-terminated; the descriptor is new.
    let fd = cvt(unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    })?;
    // SAFETY: open returned a new descriptor that nothing owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Open the absolute path `path` with no symlink anywhere in it:
/// `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS)`
/// from a descriptor of `/` on Linux, a component-by-component `O_NOFOLLOW`
/// walk elsewhere (or before Linux 5.6). A path whose literal form holds a
/// symlink is refused (`ELOOP`), so the object opened is the one at the
/// path as written.
pub fn open_no_symlinks(path: &Path, flags: libc::c_int) -> io::Result<OwnedFd> {
    let relative = path
        .strip_prefix("/")
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path is not absolute"))?;
    let root = open_dir_nofollow(Path::new("/"))?;
    let mut names = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(name) => names
                .push(CString::new(name.as_bytes()).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in path")
                })?),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "path holds '.' or '..' components",
                ));
            }
        }
    }
    let Some((last, above)) = names.split_last() else {
        return root.try_clone();
    };
    let mut current = root;
    for name in above {
        current = open_dir_beneath(current.as_fd(), name)?;
    }
    open_beneath(current.as_fd(), last, flags)
}

/// The parent of the absolute path `path`, opened like [`open_no_symlinks`],
/// and the last component's name, to act on through the parent.
pub fn open_parent_no_symlinks(path: &Path) -> io::Result<(OwnedFd, CString)> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path has no parent directory and name",
        ));
    };
    let name = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in path"))?;
    Ok((
        open_no_symlinks(parent, libc::O_RDONLY | libc::O_DIRECTORY)?,
        name,
    ))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
unsafe fn errno_location() -> *mut libc::c_int {
    // SAFETY: always valid for the calling thread.
    unsafe { libc::__errno_location() }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
unsafe fn errno_location() -> *mut libc::c_int {
    // SAFETY: always valid for the calling thread (Darwin, the BSDs).
    unsafe { libc::__error() }
}

/// Owner of the inode behind `fd`.
pub fn owner_of(fd: BorrowedFd<'_>) -> io::Result<(u32, u32)> {
    let st = fstat(fd)?;
    Ok((st.st_uid, st.st_gid))
}

/// `fstatat(AT_SYMLINK_NOFOLLOW)` of `name` in `dir`: the entry itself.
pub fn stat_entry(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<libc::stat> {
    fstatat_nofollow(dir, name)
}

/// How deep [`chown_tree_nofollow`] descends before it gives up.
const MAX_TREE_DEPTH: usize = 256;

/// Give the tree behind the directory `dir` to `uid:gid`, by descriptor:
/// each entry is `fchownat(AT_SYMLINK_NOFOLLOW)`ed in its directory (a
/// symlink is changed as the link, never its target), directories are
/// entered with `RESOLVE_NO_SYMLINKS` and checked to be the inode that was
/// listed, and nothing on another device (a mount, another subvolume) is
/// entered or changed. This replaces `chown -R uid:gid <path>`, which
/// resolved `<path>` again after it was validated.
pub fn chown_tree_nofollow(dir: BorrowedFd<'_>, uid: u32, gid: u32) -> io::Result<()> {
    let st = fstat(dir)?;
    chown_children(dir, st.st_dev, uid, gid, 0)?;
    // SAFETY: `dir` is live.
    cvt(unsafe { libc::fchown(dir.as_raw_fd(), uid, gid) })?;
    Ok(())
}

fn chown_children(
    dir: BorrowedFd<'_>,
    device: libc::dev_t,
    uid: u32,
    gid: u32,
    depth: usize,
) -> io::Result<()> {
    if depth >= MAX_TREE_DEPTH {
        return Err(io::Error::other(
            "the tree is deeper than the ownership walk descends",
        ));
    }
    for name in entry_names(dir)? {
        let st = match fstatat_nofollow(dir, &name) {
            Ok(st) => st,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => continue,
            Err(error) => return Err(error),
        };
        if st.st_dev != device {
            continue;
        }
        if is_dir(&st) {
            let child = open_dir_beneath(dir, &name)?;
            let opened = fstat(child.as_fd())?;
            if opened.st_dev != st.st_dev || opened.st_ino != st.st_ino {
                return Err(io::Error::other("a directory changed while it was given"));
            }
            chown_children(child.as_fd(), device, uid, gid, depth + 1)?;
            // SAFETY: `child` is live.
            cvt(unsafe { libc::fchown(child.as_raw_fd(), uid, gid) })?;
        } else {
            // SAFETY: `dir` is live and `name` NUL-terminated.
            cvt(unsafe {
                libc::fchownat(
                    dir.as_raw_fd(),
                    name.as_ptr(),
                    uid,
                    gid,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            })?;
        }
    }
    Ok(())
}

/// The names in the directory behind `dir`, without `.` and `..`, read
/// through a duplicate so `dir` itself is left open and unmoved.
fn entry_names(dir: BorrowedFd<'_>) -> io::Result<Vec<CString>> {
    let dup = dir.try_clone_to_owned()?;
    let raw = dup.as_raw_fd();
    // SAFETY: `raw` is a live directory descriptor; on success the stream
    // owns it (closed by closedir), on failure it is still ours.
    let stream = unsafe { libc::fdopendir(raw) };
    if stream.is_null() {
        return Err(io::Error::last_os_error());
    }
    std::mem::forget(dup);
    // SAFETY: `stream` is valid; the descriptor may share its offset with
    // `dir`, so read from the start.
    unsafe { libc::rewinddir(stream) };
    let mut names = Vec::new();
    let result = loop {
        // SAFETY: errno is thread-local; clear it to tell the end of the
        // stream from an error.
        unsafe { *errno_location() = 0 };
        // SAFETY: `stream` is valid until closedir below.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            let error = io::Error::last_os_error();
            break if error.raw_os_error().unwrap_or(0) == 0 {
                Ok(())
            } else {
                Err(error)
            };
        }
        // SAFETY: `entry` points at a dirent whose name is NUL-terminated.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            names.push(name.to_owned());
        }
    };
    // SAFETY: `stream` is valid and closed exactly once.
    unsafe { libc::closedir(stream) };
    result.map(|()| names)
}

/// Remove the entry `name` from `dir` (a file; a directory with
/// `AT_REMOVEDIR`). A missing entry is no error. `unlinkat` never follows a
/// symlink: a link is removed as the link.
pub fn remove_at(dir: BorrowedFd<'_>, name: &CStr, directory: bool) -> io::Result<()> {
    let flags = if directory { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: `dir` is live and `name` NUL-terminated.
    match cvt(unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) }) {
        Ok(_) => Ok(()),
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    fn base(temp: &Path) -> PathBuf {
        let base = temp.join("agentharborfsd");
        std::fs::create_dir(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).unwrap();
        base
    }

    fn requester() -> (u32, u32) {
        let (euid, egid) = effective_ids();
        if euid == 0 {
            (4343, 4343)
        } else {
            (euid, egid)
        }
    }

    #[test]
    fn contain_lexical_checks_refuse_outside_dot_and_dotdot() {
        let temp = tempfile::tempdir().unwrap();
        let (uid, gid) = requester();
        let root = UserRoot::open(&base(temp.path()), uid, gid).expect("open per-user root");
        let inside = root.path().join("mnt");
        assert!(root.contain("mount point", &inside).is_ok());
        for refused in [
            PathBuf::from("/etc"),
            PathBuf::from("relative/path"),
            root.path().to_path_buf(),
            root.path().join("a/../../../etc"),
            root.path().join("./a"),
            root.path().join("a/./b"),
            temp.path().join("agentharborfsd").join(format!("{}x", uid)).join("a"),
        ] {
            assert!(
                matches!(
                    root.contain("mount point", &refused),
                    Err(ContainError::Outside { .. })
                ),
                "{} must be refused",
                refused.display()
            );
        }
    }

    /// A root daemon's per-user roots are under a base it can make on each
    /// OS: `/run` on Linux, `/var/run` on macOS (no `/run` on the sealed
    /// system volume); the override still wins.
    #[test]
    fn contain_default_user_root_base_is_one_root_can_make_on_this_os() {
        #[cfg(target_os = "linux")]
        assert_eq!(DEFAULT_USER_ROOT_BASE, "/run/agentharborfsd-users");
        #[cfg(target_os = "macos")]
        assert_eq!(DEFAULT_USER_ROOT_BASE, "/var/run/agentharborfsd-users");
        // Never the socket's directory, nor inside it.
        assert!(
            !Path::new(DEFAULT_USER_ROOT_BASE)
                .starts_with(ah_domain_types::workspace::LINUX_SYSTEM_SOCKET_DIR)
        );
        assert_eq!(
            user_root_base(None, 0, None),
            PathBuf::from(DEFAULT_USER_ROOT_BASE)
        );
        assert_eq!(
            user_root_base(Some("".into()), 0, Some("/run/user/0".into())),
            PathBuf::from(DEFAULT_USER_ROOT_BASE),
            "an empty override and a runtime directory leave root's default"
        );
        assert_eq!(
            user_root_base(Some("/srv/fsd".into()), 0, None),
            PathBuf::from("/srv/fsd")
        );
        assert_eq!(
            user_root_base(None, 1000, Some("/run/user/1000".into())),
            PathBuf::from("/run/user/1000/agentharborfsd-users")
        );
        #[cfg(target_os = "macos")]
        assert!(!user_root_base(None, 501, None).starts_with("/run"));
    }

    #[test]
    fn contain_symlinked_component_is_refused_and_target_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let (uid, gid) = requester();
        let root = UserRoot::open(&base(temp.path()), uid, gid).unwrap();
        let victim = temp.path().join("victim");
        std::fs::create_dir(&victim).unwrap();
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o750)).unwrap();
        std::fs::write(victim.join("shadow"), b"secret").unwrap();
        let before = std::fs::metadata(&victim).unwrap();
        // A link in the per-user root (only the daemon could have put it
        // there) and one in the caller's own directory.
        symlink(&victim, root.path().join("link")).unwrap();
        let own = root.contain("dir", &root.path().join("own")).unwrap();
        own.ensure_dir(PRIVATE_DIR_MODE).unwrap();
        symlink(&victim, root.path().join("own/link")).unwrap();

        for refused in ["link", "link/mnt", "own/link", "own/link/mnt"] {
            let path = root.contain("mount point", &root.path().join(refused)).unwrap();
            assert!(path.check().is_err(), "check of {refused} must refuse");
            assert!(
                path.ensure_dir(0o700).is_err(),
                "{refused} must not be made"
            );
            assert!(
                path.ensure_daemon_dir().is_err(),
                "{refused} must not be made"
            );
        }
        let socket = root.contain("socket path", &root.path().join("own/link")).unwrap();
        let parent = socket.parent().unwrap().ensure_dir(0o700).unwrap();
        socket.remove_stale_entry(parent.as_fd()).unwrap();
        assert!(
            std::fs::symlink_metadata(root.path().join("own/link")).is_err(),
            "the link itself is removed"
        );
        let after = std::fs::metadata(&victim).unwrap();
        assert_eq!(
            (before.uid(), before.gid(), before.mode()),
            (after.uid(), after.gid(), after.mode())
        );
        assert_eq!(std::fs::read(victim.join("shadow")).unwrap(), b"secret");
        assert!(
            !victim.join("mnt").exists(),
            "nothing was made through a link"
        );
    }

    #[test]
    fn contain_ensure_dir_gives_only_the_last_directory_to_the_user() {
        let temp = tempfile::tempdir().unwrap();
        let (uid, gid) = requester();
        let euid = effective_ids().0;
        let root = UserRoot::open(&base(temp.path()), uid, gid).unwrap();
        let root_meta = std::fs::metadata(root.path()).unwrap();
        assert_eq!(root_meta.uid(), euid, "the per-user root is the daemon's");
        assert_eq!(root_meta.mode() & 0o777, 0o755);
        let path = root.contain("mount point", &root.path().join("a/b/mnt")).unwrap();
        path.ensure_dir(0o700).unwrap();
        for dir in ["a", "a/b"] {
            let meta = std::fs::metadata(root.path().join(dir)).unwrap();
            assert_eq!((meta.uid(), meta.mode() & 0o777), (euid, 0o755), "{dir}");
        }
        let meta = std::fs::metadata(root.path().join("a/b/mnt")).unwrap();
        assert_eq!(
            (meta.uid(), meta.gid(), meta.mode() & 0o777),
            (uid, gid, 0o700)
        );
        // Asking again keeps it the user's.
        path.ensure_dir(0o700).unwrap();
        let daemon = root.contain_daemon_dir("runtime dir", FUSE_RUNTIME_DIR_NAME).unwrap();
        daemon.ensure_daemon_dir().unwrap();
        let meta = std::fs::metadata(root.path().join("fuse-runtime")).unwrap();
        assert_eq!((meta.uid(), meta.mode() & 0o777), (euid, 0o755));
    }

    #[test]
    fn contain_a_users_directory_never_holds_another_contained_path() {
        let temp = tempfile::tempdir().unwrap();
        let (uid, gid) = requester();
        if effective_ids().0 != 0 {
            // The daemon and its caller are one user: nothing to tell apart.
            return;
        }
        let root = UserRoot::open(&base(temp.path()), uid, gid).unwrap();
        root.contain("mount point", &root.path().join("own"))
            .unwrap()
            .ensure_dir(0o700)
            .unwrap();
        let nested = root.contain("mount point", &root.path().join("own/mnt")).unwrap();
        assert!(matches!(nested.check(), Err(ContainError::Foreign { .. })));
        assert!(matches!(
            nested.ensure_dir(0o700),
            Err(ContainError::Foreign { .. })
        ));
        assert!(!root.path().join("own/mnt").exists());
        // A directory the daemon keeps is never handed over as a caller's.
        root.contain("runtime dir", &root.path().join("kept"))
            .unwrap()
            .ensure_daemon_dir()
            .unwrap();
        let kept = root.contain("mount point", &root.path().join("kept")).unwrap();
        assert!(matches!(kept.check(), Err(ContainError::Foreign { .. })));
        assert!(matches!(
            kept.ensure_dir(0o700),
            Err(ContainError::Foreign { .. })
        ));
        assert_eq!(
            std::fs::metadata(root.path().join("kept")).unwrap().uid(),
            0
        );
        // Another uid's entry is never removed.
        let socket = root.contain("socket path", &root.path().join("own/sock")).unwrap();
        let parent = socket.parent().unwrap().ensure_dir(0o700).unwrap();
        std::fs::write(root.path().join("own/sock"), b"x").unwrap();
        std::os::unix::fs::chown(root.path().join("own/sock"), Some(4444), Some(4444)).unwrap();
        assert!(matches!(
            socket.remove_stale_entry(parent.as_fd()),
            Err(ContainError::Foreign { .. })
        ));
        assert!(root.path().join("own/sock").exists());
    }

    #[test]
    fn contain_stale_entry_removal_never_removes_a_directory() {
        let temp = tempfile::tempdir().unwrap();
        let (uid, gid) = requester();
        let root = UserRoot::open(&base(temp.path()), uid, gid).unwrap();
        let path = root.contain("socket path", &root.path().join("rt/shadow")).unwrap();
        let parent = path.parent().unwrap().ensure_dir(0o700).unwrap();
        std::fs::create_dir(root.path().join("rt/shadow")).unwrap();
        assert!(matches!(
            path.remove_stale_entry(parent.as_fd()),
            Err(ContainError::Occupied { .. })
        ));
        assert!(root.path().join("rt/shadow").is_dir());
        // A socket directly in the per-user root has no directory of its own.
        let flat = root.contain("socket path", &root.path().join("sock")).unwrap();
        assert!(matches!(flat.parent(), Err(ContainError::Outside { .. })));
    }

    #[test]
    fn contain_user_root_refuses_a_base_others_may_write() {
        let temp = tempfile::tempdir().unwrap();
        let base = base(temp.path());
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o777)).unwrap();
        let (uid, gid) = requester();
        assert!(UserRoot::open(&base, uid, gid).is_err());
        assert!(!base.join(uid.to_string()).exists());
    }

    #[test]
    fn contain_the_daemons_own_directories_are_refused_to_callers() {
        let temp = tempfile::tempdir().unwrap();
        let (uid, gid) = requester();
        let root = UserRoot::open(&base(temp.path()), uid, gid).unwrap();
        for refused in [
            "fuse-runtime",
            "fuse-runtime/fs-config.json",
            "fuse-runtime/tmpfs-backstore",
            "FUSE-Runtime/mnt",
        ] {
            let path = root.path().join(refused);
            assert!(
                matches!(
                    root.contain("mount point", &path),
                    Err(ContainError::Reserved { .. })
                ),
                "{refused} must be refused"
            );
        }
        // A name that only starts like one is the caller's.
        assert!(root.contain("mount point", &root.path().join("fuse-runtime-2/mnt")).is_ok());
        // The daemon reaches its own directories, and only those.
        assert!(root.contain_daemon_dir("runtime dir", FUSE_RUNTIME_DIR_NAME).is_ok());
        for refused in ["sessions", "fuse-runtime/x", "../fuse-runtime"] {
            assert!(
                root.contain_daemon_dir("runtime dir", refused).is_err(),
                "{refused} is not a directory of the daemon's"
            );
        }
        assert!(!root.path().join(FUSE_RUNTIME_DIR_NAME).exists());
    }

    /// Audit review (mount crossing): a directory under the per-user root
    /// that is on another filesystem (a mount: a caller's FUSE server
    /// reporting root's uid and mode 0755 for its root) is refused as an
    /// ancestor, and the same check refuses a caller's directory that is
    /// already a mount point. A synthetic `stat` stands in for the mount, so
    /// this runs unprivileged.
    #[test]
    fn contain_a_directory_on_another_filesystem_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let (uid, gid) = requester();
        let root = UserRoot::open(&base(temp.path()), uid, gid).unwrap();
        let path = root.contain("mount point", &root.path().join("a/b")).unwrap();
        // SAFETY: an all-zero `stat` is a valid value.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        st.st_mode = libc::S_IFDIR | 0o755;
        st.st_uid = effective_ids().0;
        st.st_dev = root.dev;
        assert!(
            path.check_ancestor(&st).is_ok(),
            "a directory of the daemon's on the root's filesystem is an ancestor"
        );
        st.st_dev = root.dev ^ 1;
        assert!(
            matches!(
                path.check_ancestor(&st),
                Err(ContainError::Occupied { detail, .. }) if detail == ANCESTOR_MOUNT_DETAIL
            ),
            "an ancestor on another filesystem must be refused"
        );
        assert!(matches!(
            path.check_same_filesystem(&st, LEAF_MOUNT_DETAIL),
            Err(ContainError::Occupied { detail, .. }) if detail == LEAF_MOUNT_DETAIL
        ));
        // The refusal names the per-user root, as every containment refusal.
        let text = path.check_ancestor(&st).unwrap_err().to_string();
        assert!(
            text.contains("refused") && text.contains("per-user root"),
            "{text}"
        );
    }

    /// Audit review (hard-linked socket): a caller who owns the runtime
    /// directory hard-links another socket in at the socket path; the daemon
    /// gives away nothing with a second link, and changes nothing about it.
    #[test]
    fn contain_a_hard_linked_socket_is_not_given() {
        let temp = tempfile::tempdir().unwrap();
        let (euid, egid) = effective_ids();
        let socket = temp.path().join("sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
        let elsewhere = temp.path().join("elsewhere");
        std::fs::hard_link(&socket, &elsewhere).unwrap();
        let dir = open_dir_nofollow(temp.path()).unwrap();
        let mode = |path: &Path| std::fs::symlink_metadata(path).unwrap().mode() & 0o777;

        let refused = give_socket_at(dir.as_fd(), c"sock", euid, egid, 0o660);
        assert!(
            refused.as_ref().is_err_and(|e| e.to_string().contains("links")),
            "a socket with two links must not be given: {refused:?}"
        );
        assert_eq!(
            mode(socket.as_path()),
            0o600,
            "a linked socket is left as it was"
        );

        // The control: with its one link, the socket is given.
        std::fs::remove_file(&elsewhere).unwrap();
        give_socket_at(dir.as_fd(), c"sock", euid, egid, 0o660).unwrap();
        assert_eq!(mode(socket.as_path()), 0o660);
    }

    /// Audit review (sun_path): the base of an unprivileged macOS daemon
    /// without `XDG_RUNTIME_DIR` keeps the longest interpose socket a client
    /// names within macOS's 104-byte `sun_path` (Linux allows 108), where
    /// `$TMPDIR/agentharborfsd` (about 63 bytes) did not; and a non-root
    /// daemon makes its base private (0700) and refuses a symlinked one.
    #[test]
    fn contain_unprivileged_base_is_short_and_private() {
        const SUN_PATH_MAX: usize = 104;
        // `<pid>-<n>-<8 hex>`: a macOS pid has at most 5 digits; 6 digits
        // of the per-process counter.
        let suffix = format!(
            "/{}/interpose-sessions/99999-999999-ffffffff/agentharborfs.sock",
            u32::MAX
        );
        for base in [
            private_tmp_base(u32::MAX),
            PathBuf::from(DEFAULT_USER_ROOT_BASE),
        ] {
            let length = base.as_os_str().len() + suffix.len();
            assert!(
                length < SUN_PATH_MAX,
                "{}{suffix} is {length} bytes; with its NUL it must fit in {SUN_PATH_MAX}",
                base.display()
            );
        }
        #[cfg(target_os = "macos")]
        assert_eq!(user_root_base(None, 501, None), private_tmp_base(501));

        let temp = tempfile::tempdir().unwrap();
        let (uid, gid) = requester();
        let fresh = temp.path().join("ahfsd-fresh");
        UserRoot::open(&fresh, uid, gid).unwrap();
        if effective_ids().0 != 0 {
            let mode = std::fs::metadata(&fresh).unwrap().mode() & 0o777;
            assert_eq!(mode, 0o700, "a non-root daemon's base is private");
        }
        // An existing base an earlier daemon made 0755 is tightened too.
        let older = temp.path().join("ahfsd-older");
        std::fs::create_dir(&older).unwrap();
        std::fs::set_permissions(&older, std::fs::Permissions::from_mode(0o755)).unwrap();
        UserRoot::open(&older, uid, gid).unwrap();
        if effective_ids().0 != 0 {
            let mode = std::fs::metadata(&older).unwrap().mode() & 0o777;
            assert_eq!(
                mode, 0o700,
                "a non-root daemon's existing base is made private"
            );
        }
        let link = temp.path().join("ahfsd-link");
        symlink(&fresh, &link).unwrap();
        assert!(
            UserRoot::open(&link, uid, gid).is_err(),
            "a symlinked base is refused"
        );
    }
}
