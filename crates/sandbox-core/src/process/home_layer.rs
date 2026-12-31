// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The dynamic-mode home layer
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.3).
//!
//! A write in a home that the launch did not grant lands in a throwaway
//! overlay whose lower layer is the home, and disappears when the sandbox
//! ends; `/var/tmp` gets a private directory beside the layers. The parent
//! ([`HomeLayerSession`]) creates the launch's layer directory on disk
//! before it forks, holds it open and locked while the sandbox lives,
//! watches its size and the free space under it (turning the layers
//! read-only at a limit, never ending the session), and after the sandbox
//! has exited reports what was discarded and removes the directory through
//! its handle; a later launch removes the directory of a launcher that
//! crashed. The child ([`ProcessManager::mount_home_layers`]) lays the
//! overlays, split around the host mounts below a home, and mounts the
//! private `/var/tmp`.
//!
//! Every failure is in the safe direction: a home without a layer is sealed
//! read-only with the rest of the tree ([`sandbox_fs::policy::plan_write_policy`]),
//! never left writable on the host, and a layer root another user could
//! have prepared refuses the launch.

use std::ffi::{CString, OsStr, OsString};
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nix::libc;
use sandbox_fs::mount_api;
use sandbox_fs::policy::{self, WritePlan};
use tracing::{debug, info, warn};

use super::ProcessManager;
use super::git_take_back::{self, WorktreeTakeBack};
use crate::Result;
use crate::error::Error;

/// The launcher's environment variable that moves the layer root away from
/// [`default_layer_root`]. Read by the launcher only, never from a
/// repository's configuration: the root decides where a session's writes
/// are kept and how much disk they may take.
pub const HOME_LAYER_DIR_ENV: &str = "AH_SANDBOX_HOME_LAYER_DIR";
/// The launcher's environment variable that sets the layer's cap in bytes
/// (default [`MAX_SIZE_BYTES`]); for tests and measurement.
pub const HOME_LAYER_MAX_BYTES_ENV: &str = "AH_SANDBOX_HOME_LAYER_MAX_BYTES";
/// The launcher's environment variable that sets the free-space check's
/// interval in seconds (default 10; the size is checked every sixth); for
/// tests and measurement.
pub const HOME_LAYER_CHECK_SECONDS_ENV: &str = "AH_SANDBOX_HOME_LAYER_CHECK_SECONDS";

/// The free space the layer's filesystem must keep: this, or
/// [`MIN_FREE_PERCENT`] of the filesystem when that is more.
pub const MIN_FREE_BYTES: u64 = 5 << 30;
/// See [`MIN_FREE_BYTES`].
pub const MIN_FREE_PERCENT: u64 = 5;
/// The most a launch's layer may hold before it turns read-only.
pub const MAX_SIZE_BYTES: u64 = 16 << 30;
/// The share of the cap at which the launcher warns once.
const WARN_PERCENT: u64 = 80;
/// How often, in seconds, the watcher checks the free space by default.
const FREE_CHECK_SECONDS: u64 = 10;
/// Every how many free-space checks the watcher measures the layer's size.
const SIZE_CHECK_EVERY: u32 = 6;

/// Filesystem types of a home that gets no layer: their files may change
/// under the overlay from another host or another process, which overlayfs
/// does not support, and an overlay over them is not shown to be safe.
/// Every FUSE filesystem counts too ([`gets_no_layer`]).
pub const NETWORK_FILESYSTEMS: &[&str] = &[
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "smbfs",
    "9p",
    "virtiofs",
    "fuse.sshfs",
    "ceph",
    "glusterfs",
    "fuse.glusterfs",
    "afs",
    "lustre",
    "fuse",
    "fuseblk",
];

/// Whether a home part of filesystem type `fstype` gets no layer and stays
/// read-only: one of [`NETWORK_FILESYSTEMS`], or any FUSE filesystem
/// (`fuse.<name>`: bindfs, mergerfs, rclone, gocryptfs and the like).
pub fn gets_no_layer(fstype: &str) -> bool {
    NETWORK_FILESYSTEMS.contains(&fstype) || fstype.starts_with("fuse.")
}

/// The name of a launch directory's lock file, and of the root's own lock.
const LOCK_FILE: &str = ".lock";
/// The launch directory's entry that the private `/var/tmp` is bound from.
const VAR_TMP_DIR: &str = "var-tmp";
/// The launch directory's record of the mounted layers, written by the
/// sandbox's setup and read by the launcher.
const MOUNTED_FILE: &str = "mounted";
/// The key, in [`MOUNTED_FILE`], of a file the setup made in the private
/// `/var/tmp` as the mount point of a carried file; not a session's write.
const MOUNT_POINT_KEY: &str = "point";
/// The private `/var/tmp`'s mount point.
const VAR_TMP: &str = "/var/tmp";
/// The mode of the layer root, its parent and every directory of a layer.
const PRIVATE_DIR_MODE: libc::mode_t = 0o700;
/// The private `/var/tmp`'s mode, the usual one of `/var/tmp`.
const VAR_TMP_MODE: libc::mode_t = 0o1777;
/// How many discarded files the end-of-session line names.
const NAMED_DISCARDS: usize = 3;

/// `/var/tmp/agent-harbor-<uid>/home-layers`: on disk (a home layer may
/// hold a build's worth of files), outside the homes, and per user.
pub fn default_layer_root(uid: u32) -> PathBuf {
    PathBuf::from(format!("/var/tmp/agent-harbor-{uid}/home-layers"))
}

/// The layer roots a sandbox hides (§5.4.3): the one `config` names, and
/// the default one of the caller's user, where other launches keep theirs.
pub(crate) fn roots_to_hide(config: Option<&HomeLayerConfig>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = config.map(|config| config.root.clone()).into_iter().collect();
    let default = default_layer_root(nix::unistd::geteuid().as_raw());
    if !roots.contains(&default) {
        roots.push(default);
    }
    roots
}

/// Create the caller's default layer root, so that every sandbox can hide
/// it before a later launch puts a layer there (§5.4.3, "The layer
/// directory"). `Err` says what is wrong with it.
pub(crate) fn create_default_root() -> std::result::Result<(), String> {
    let uid = nix::unistd::geteuid().as_raw();
    open_layer_root(&default_layer_root(uid), uid)
        .map(drop)
        .map_err(|failure| failure.to_string())
}

/// What a launch asks for: a home layer under `root`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HomeLayerConfig {
    /// The layer root; see [`default_layer_root`].
    pub root: PathBuf,
    /// The cap in bytes, past which the layer turns read-only.
    #[serde(default = "default_max_bytes")]
    pub max_bytes: u64,
    /// The free-space check's interval in seconds.
    #[serde(default = "default_check_seconds")]
    pub check_seconds: u64,
    /// The launch's linked worktree whose commits come back from the layer
    /// (`super::git_take_back`); `None` when the workspace is none.
    #[serde(default)]
    pub worktree: Option<WorktreeTakeBack>,
}

fn default_max_bytes() -> u64 {
    MAX_SIZE_BYTES
}

fn default_check_seconds() -> u64 {
    FREE_CHECK_SECONDS
}

impl HomeLayerConfig {
    /// A layer under `root` with the default limits.
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            max_bytes: MAX_SIZE_BYTES,
            check_seconds: FREE_CHECK_SECONDS,
            worktree: None,
        }
    }

    /// The layer a launcher gives a dynamic-mode sandbox: under
    /// [`HOME_LAYER_DIR_ENV`] or [`default_layer_root`], with the limits of
    /// [`HOME_LAYER_MAX_BYTES_ENV`] and [`HOME_LAYER_CHECK_SECONDS_ENV`]
    /// when they hold a positive number. The launcher's environment only;
    /// no configuration file is read.
    pub fn from_launcher_environment() -> Self {
        let root = std::env::var_os(HOME_LAYER_DIR_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| default_layer_root(nix::unistd::geteuid().as_raw()));
        let number = |key: &str| {
            std::env::var(key)
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|value| *value > 0)
        };
        Self {
            root,
            max_bytes: number(HOME_LAYER_MAX_BYTES_ENV).unwrap_or(MAX_SIZE_BYTES),
            check_seconds: number(HOME_LAYER_CHECK_SECONDS_ENV).unwrap_or(FREE_CHECK_SECONDS),
            worktree: None,
        }
    }
}

/// What the child needs to lay the home layers: computed in the parent.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct PreparedHomeLayer {
    /// This launch's layer directory, `<root>/<launch id>`.
    pub(crate) dir: PathBuf,
    /// The layer root, hidden in the sandbox.
    pub(crate) root: PathBuf,
    /// The homes to layer (`HOME`, the account's own home).
    pub(crate) homes: Vec<PathBuf>,
    /// The `readonly_paths` the seal leaves out: a linked worktree's
    /// metadata whose commits come back ([`HomeLayerSession::arm_take_back`]).
    #[serde(default)]
    pub(crate) released: Vec<PathBuf>,
}

/// Why [`HomeLayerSession::open`] gives no layer.
#[derive(Debug)]
pub(crate) enum OpenFailure {
    /// The launch runs without a layer: its homes are sealed read-only
    /// (§5.4.3, "When there is no layer").
    NoLayer(String),
    /// The layer root, or its parent, is a link, belongs to another user
    /// or is open to others: the launch refuses.
    Refuse(String),
}

impl std::fmt::Display for OpenFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoLayer(why) | Self::Refuse(why) => f.write_str(why),
        }
    }
}

/// A launch's layer directory, held open by the parent while its sandbox
/// lives, and reported and removed through that handle when this is
/// dropped.
pub(crate) struct HomeLayerSession {
    prepared: PreparedHomeLayer,
    /// The layer root, which holds the launch directory's name.
    root_fd: OwnedFd,
    /// The launch directory itself.
    dir_fd: OwnedFd,
    /// The launch directory's name in the root.
    dir_name: OsString,
    /// The flock on `<dir>/.lock`: while held, no other launch removes the
    /// directory.
    _lock: File,
    max_bytes: u64,
    check_seconds: u64,
    watcher: Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>,
}

impl HomeLayerSession {
    /// Create this launch's layer directory under `config.root` for
    /// `homes`, after removing the directories of launches that are gone.
    /// `grants` are the launch's writable mounts.
    pub(crate) fn open(
        config: &HomeLayerConfig,
        homes: &[PathBuf],
        grants: &[PathBuf],
    ) -> std::result::Result<Self, OpenFailure> {
        use OpenFailure::NoLayer;
        let uid = nix::unistd::geteuid().as_raw();
        let root = &config.root;
        if !policy::is_normalized_absolute(root) || root.parent().and_then(Path::parent).is_none() {
            return Err(NoLayer(format!(
                "the layer root {} is not a normalized absolute path two levels below /",
                root.display()
            )));
        }
        // The private `/tmp` and `/dev/shm` are mounted before the layers,
        // and would cover the directory the overlays need.
        if root.starts_with("/tmp") || root.starts_with("/dev/shm") {
            return Err(NoLayer(format!(
                "the layer root {} lies below /tmp or /dev/shm, which the sandbox replaces",
                root.display()
            )));
        }
        // Outside every home and grant, compared both as named and as the
        // directories they are (a link in a home's path).
        let canonical =
            |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        for area in homes.iter().chain(grants) {
            for (a, r) in [
                (area.clone(), root.clone()),
                (canonical(area), canonical(root)),
            ] {
                if r.starts_with(&a) || a.starts_with(&r) {
                    return Err(NoLayer(format!(
                        "the layer root {} overlaps {}, which the sandbox layers or grants",
                        root.display(),
                        area.display()
                    )));
                }
            }
        }
        let root_fd = open_layer_root(root, uid)?;
        check_free_space(root).map_err(NoLayer)?;
        for home in homes {
            if let Some(fstype) = filesystem_type(home) {
                if gets_no_layer(&fstype) {
                    return Err(NoLayer(format!(
                        "{} is on a network or FUSE filesystem ({fstype})",
                        home.display()
                    )));
                }
            }
        }

        // The root's lock serializes creating a launch directory with the
        // sweep, so the sweep never takes a directory that is being made.
        let root_lock = open_lock_at(root_fd.as_raw_fd(), true)
            .and_then(|file| flock(&file, libc::LOCK_EX).map(|()| file))
            .map_err(|e| {
                NoLayer(format!(
                    "cannot lock the layer root {}: {e}",
                    root.display()
                ))
            })?;
        let claimed = sweep_locked(&root_fd, root);
        let made = create_launch_dir(&root_fd);
        drop(root_lock);
        // Before this launch records its own worktree: the commits of
        // launches that ended without their take-back, outside the root's
        // lock, so that other launches do not wait for it.
        take_back_claimed(&root_fd, root, claimed);
        let (dir_name, dir_fd, lock) = made.map_err(|e| {
            NoLayer(format!(
                "cannot create a layer directory in {}: {e}",
                root.display()
            ))
        })?;
        let dir = root.join(&dir_name);
        info!(dir = %dir.display(), "home layer directory created");
        Ok(Self {
            prepared: PreparedHomeLayer {
                dir,
                root: root.clone(),
                homes: homes.to_vec(),
                released: Vec::new(),
            },
            root_fd,
            dir_fd,
            dir_name,
            _lock: lock,
            max_bytes: config.max_bytes,
            check_seconds: config.check_seconds.max(1),
            watcher: None,
        })
    }

    pub(crate) fn prepared(&self) -> &PreparedHomeLayer {
        &self.prepared
    }

    /// Let the commits of the linked worktree `take_back` come back from
    /// this layer when the session ends (§5.4.3, "A linked Git worktree"):
    /// record it, and release its metadata from the seal. `Err` says why
    /// not; the metadata then stays read-only.
    pub(crate) fn arm_take_back(
        &mut self,
        take_back: &WorktreeTakeBack,
        grants: &[PathBuf],
    ) -> std::result::Result<(), String> {
        git_take_back::arm(&self.dir_fd, take_back, &self.prepared.homes, grants)?;
        self.prepared.released = take_back.read_only.clone();
        Ok(())
    }

    /// Watch the layer while the sandbox whose setup helper is `helper`
    /// lives (§5.4.3, "Limits"): warn once at [`WARN_PERCENT`] of the cap,
    /// and at the cap or the free-space floor make the layers read-only in
    /// the sandbox. The sandbox is never ended for its layer.
    pub(crate) fn watch(&mut self, helper: nix::unistd::Pid) {
        // A pidfd names the helper itself, never a process that reused its
        // PID, and lets the watcher join its namespaces.
        let pidfd = match pidfd_open(helper) {
            Ok(fd) => fd,
            Err(e) => {
                warn!(error = %e, "cannot watch the home layer; the layer has no size limit");
                return;
            }
        };
        let dir_fd = match self.dir_fd.try_clone() {
            Ok(fd) => fd,
            Err(e) => {
                warn!(error = %e, "cannot watch the home layer; the layer has no size limit");
                return;
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let watched = Watched {
            helper: pidfd,
            dir_fd,
            dir: self.prepared.dir.clone(),
            root: self.prepared.root.clone(),
            max_bytes: self.max_bytes,
            check_seconds: self.check_seconds,
        };
        let spawned = std::thread::Builder::new()
            .name("ah-home-layer-watch".to_string())
            .spawn(move || watched.run(&stopped));
        match spawned {
            Ok(handle) => self.watcher = Some((stop, handle)),
            Err(e) => warn!(
                error = %e,
                "cannot start the home layer watcher; the layer has no size limit"
            ),
        }
    }
}

impl Drop for HomeLayerSession {
    fn drop(&mut self) {
        if let Some((stop, handle)) = self.watcher.take() {
            stop.store(true, Ordering::Relaxed);
            let _ = handle.join();
        }
        // Before anything else reads the worktree's Git state: its commits
        // come back from the layer, or the layer is kept for a later launch.
        let Some(settled) =
            git_take_back::take_back_and_report(&self.dir_fd, &self.prepared.dir, &self.dir_name)
        else {
            // The layer still holds commits: nothing is discarded yet.
            return;
        };
        report_discarded(&self.dir_fd, &settled);
        match remove_launch_dir(&self.root_fd, &self.dir_name, &self.dir_fd) {
            Ok(()) => debug!(dir = %self.prepared.dir.display(), "home layer removed"),
            Err(e) => warn!(
                dir = %self.prepared.dir.display(),
                error = %e,
                "cannot remove the home layer; the next launch removes it"
            ),
        }
    }
}

/// What the watcher thread holds.
struct Watched {
    helper: OwnedFd,
    dir_fd: OwnedFd,
    dir: PathBuf,
    root: PathBuf,
    max_bytes: u64,
    check_seconds: u64,
}

impl Watched {
    fn run(self, stop: &AtomicBool) {
        let mut ticks = 0u32;
        let mut warned = false;
        let mut read_only: Vec<PathBuf> = Vec::new();
        let mut given_up: Vec<PathBuf> = Vec::new();
        let mut sealed = false;
        loop {
            // Sleep in short steps, so a stop is seen within a second.
            for _ in 0..self.check_seconds {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            if stop.load(Ordering::Relaxed) || sealed {
                return;
            }
            ticks = ticks.wrapping_add(1);
            let mut reason = check_free_space(&self.root).err();
            if reason.is_none() && ticks.is_multiple_of(SIZE_CHECK_EVERY) {
                let size = self.dir_fd.try_clone().map(tree_size).unwrap_or_default();
                if size >= self.max_bytes {
                    reason = Some(format!(
                        "it holds {} MiB, and its cap is {} MiB",
                        size >> 20,
                        self.max_bytes >> 20
                    ));
                } else if !warned && size >= self.max_bytes / 100 * WARN_PERCENT {
                    warned = true;
                    report(format_args!(
                        "ah: the home layer {} holds {} MiB, {WARN_PERCENT} % of its cap of {} \
                         MiB; at the cap its writes fail with \"read-only file system\"",
                        self.dir.display(),
                        size >> 20,
                        self.max_bytes >> 20
                    ));
                }
            }
            let Some(reason) = reason else {
                continue;
            };
            let pending: Vec<PathBuf> = read_mounted(&self.dir_fd)
                .into_iter()
                .filter(|(key, _)| key != MOUNT_POINT_KEY)
                .map(|(_, path)| path)
                .filter(|path| !read_only.contains(path) && !given_up.contains(path))
                .collect();
            // `EBUSY` (a file open for writing) is tried again; any other
            // refusal is final, and said once.
            let mut busy: Vec<String> = Vec::new();
            let mut lost: Vec<String> = Vec::new();
            if pending.is_empty() && read_only.is_empty() && given_up.is_empty() {
                lost.push("the sandbox recorded no layer mounts".to_string());
            } else {
                match set_read_only_in_sandbox(&self.helper, &pending) {
                    // The launcher's own pipe or fork failed: tried again.
                    Err(e) => busy.push(format!("cannot reach the sandbox's mounts: {e}")),
                    Ok(results) => {
                        for (path, result) in pending.iter().zip(results) {
                            match result {
                                Ok(()) => read_only.push(path.clone()),
                                Err(e) if e.raw_os_error() == Some(libc::EBUSY) => {
                                    busy.push(format!("{}: {e}", path.display()));
                                }
                                Err(e) => {
                                    lost.push(format!("{}: {e}", path.display()));
                                    given_up.push(path.clone());
                                }
                            }
                        }
                    }
                }
            }
            if !read_only.is_empty() && busy.is_empty() && lost.is_empty() {
                let paths: Vec<String> =
                    read_only.iter().map(|path| path.display().to_string()).collect();
                report(format_args!(
                    "ah: the home layer {} reached its limit ({reason}); writes in {} now fail \
                     with \"read-only file system\"",
                    self.dir.display(),
                    paths.join(", ")
                ));
            }
            if !lost.is_empty() {
                report(format_args!(
                    "ah: the home layer {} reached its limit ({reason}) and cannot be made \
                     read-only ({}); it keeps growing until the session ends",
                    self.dir.display(),
                    lost.join("; ")
                ));
            }
            if !busy.is_empty() {
                report(format_args!(
                    "ah: the home layer {} reached its limit ({reason}) and is not read-only \
                     yet ({}); it is tried again at the next check that finds the limit",
                    self.dir.display(),
                    busy.join("; ")
                ));
            }
            sealed = busy.is_empty();
        }
    }
}

/// One line on the launcher's standard error, and in its log.
fn report(line: std::fmt::Arguments<'_>) {
    // Paths a session wrote may hold terminal control sequences.
    let text = git_take_back::printable(&line.to_string());
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "{text}");
    warn!("{text}");
}

/// `fspick(2)`'s flags and `fsconfig(2)`'s commands (`linux/mount.h`).
const FSPICK_CLOEXEC: libc::c_uint = 0x1;
const FSPICK_SYMLINK_NOFOLLOW: libc::c_uint = 0x2;
const FSCONFIG_SET_FLAG: libc::c_uint = 0;
const FSCONFIG_CMD_RECONFIGURE: libc::c_uint = 7;

/// Make the filesystem mounted at each of `paths` in the sandbox's mount
/// namespace read-only: a process forked for it joins the user and mount
/// namespaces of the sandbox's setup helper (`helper`, a pidfd; the
/// launcher's user owns them, so the joined process holds every capability
/// there) and reconfigures each overlay read-only (`fspick`, `fsconfig`
/// `ro`, then `FSCONFIG_CMD_RECONFIGURE`), never through a link. A
/// filesystem setting covers every mount of it: a pin, a bind, a copy in a
/// namespace the session made. Returns one result per path; `EBUSY` means a
/// file there is open for writing.
fn set_read_only_in_sandbox(
    helper: &OwnedFd,
    paths: &[PathBuf],
) -> std::io::Result<Vec<std::io::Result<()>>> {
    let cpaths = paths
        .iter()
        .map(|path| {
            CString::new(path.as_os_str().as_bytes())
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
        })
        .collect::<std::io::Result<Vec<CString>>>()?;
    let mut fds: [RawFd; 2] = [0; 2];
    // SAFETY: pipe2(2) fills the two descriptors of a valid array.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: pipe2 returned two new descriptors that nothing else owns.
    let (read_end, write_end) =
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    // SAFETY: the child below makes only async-signal-safe system calls on
    // memory prepared before the fork, and ends with `_exit`.
    match unsafe { nix::unistd::fork() }.map_err(io_error)? {
        nix::unistd::ForkResult::Child => {
            let errno = || std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            // SAFETY: setns(2) on a pidfd this process holds.
            let joined = unsafe {
                libc::syscall(
                    libc::SYS_setns,
                    helper.as_raw_fd(),
                    libc::CLONE_NEWUSER | libc::CLONE_NEWNS,
                )
            };
            let joined = if joined == 0 { 0 } else { errno() };
            for path in &cpaths {
                let code = if joined != 0 {
                    joined
                } else {
                    // SAFETY: fspick(2) of a NUL-terminated path; a new
                    // descriptor or -1.
                    let fd = unsafe {
                        libc::syscall(
                            libc::SYS_fspick,
                            libc::AT_FDCWD,
                            path.as_ptr(),
                            FSPICK_CLOEXEC | FSPICK_SYMLINK_NOFOLLOW,
                        )
                    };
                    if fd < 0 {
                        errno()
                    } else {
                        // SAFETY: fsconfig(2) on the descriptor just
                        // opened: set the flag "ro", then reconfigure.
                        let set = unsafe {
                            libc::syscall(
                                libc::SYS_fsconfig,
                                fd,
                                FSCONFIG_SET_FLAG,
                                c"ro".as_ptr(),
                                std::ptr::null::<libc::c_void>(),
                                0,
                            )
                        };
                        let rc = if set == 0 {
                            // SAFETY: as above.
                            unsafe {
                                libc::syscall(
                                    libc::SYS_fsconfig,
                                    fd,
                                    FSCONFIG_CMD_RECONFIGURE,
                                    std::ptr::null::<libc::c_char>(),
                                    std::ptr::null::<libc::c_void>(),
                                    0,
                                )
                            }
                        } else {
                            set
                        };
                        let code = if rc == 0 { 0 } else { errno() };
                        // SAFETY: closes the descriptor opened above; `fd`
                        // came from a syscall returning a descriptor.
                        unsafe { libc::close(fd as RawFd) };
                        code
                    }
                };
                let bytes = code.to_ne_bytes();
                // SAFETY: write(2) of a local buffer to the pipe.
                unsafe {
                    libc::write(write_end.as_raw_fd(), bytes.as_ptr().cast(), bytes.len());
                }
            }
            // SAFETY: ends the forked process without running destructors.
            unsafe { libc::_exit(0) }
        }
        nix::unistd::ForkResult::Parent { child } => {
            drop(write_end);
            let mut bytes = Vec::new();
            let read = File::from(read_end).read_to_end(&mut bytes);
            let _ = nix::sys::wait::waitpid(child, None);
            read?;
            let codes: Vec<i32> = bytes
                .chunks_exact(4)
                .map(|chunk| i32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                .collect();
            if codes.len() != paths.len() {
                return Err(std::io::Error::other("the forked process ended early"));
            }
            Ok(codes
                .into_iter()
                .map(|code| {
                    if code == 0 {
                        Ok(())
                    } else {
                        Err(std::io::Error::from_raw_os_error(code))
                    }
                })
                .collect())
        }
    }
}

/// Print the end-of-session line (§5.4.3, "At the end of a session"): how
/// many files the session wrote in its layers and its `/var/tmp`, all now
/// discarded, and the first few by their path in the sandbox.
fn report_discarded(dir_fd: &OwnedFd, exclude: &[PathBuf]) {
    let (count, named) = discarded_files(dir_fd, exclude);
    if count == 0 {
        return;
    }
    // The session named these files: their control characters are escaped.
    let names: Vec<String> = named
        .iter()
        .map(|path| git_take_back::printable(&path.to_string_lossy()))
        .collect();
    let more = if count > named.len() { ", ..." } else { "" };
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(
        stderr,
        "ah: the sandbox ended; {count} file(s) it wrote outside its writable areas are \
         discarded: {}{more}. To keep a directory, launch with --mount-rw <dir>",
        names.join(", ")
    );
    info!(count, first = ?named, "home layer: discarded files reported");
}

/// The files written in the layers the setup recorded and in the private
/// `/var/tmp`: their number, and the first [`NAMED_DISCARDS`] by their path
/// in the sandbox. A whiteout (a deletion) and a directory are not counted,
/// nor anything at or below `exclude` (what a worktree's take-back accounts
/// for in its own end lines).
fn discarded_files(dir_fd: &OwnedFd, exclude: &[PathBuf]) -> (usize, Vec<PathBuf>) {
    let mut count = 0usize;
    let mut named: Vec<PathBuf> = Vec::new();
    let (points, layers): (Vec<_>, Vec<_>) =
        read_mounted(dir_fd).into_iter().partition(|(key, _)| key == MOUNT_POINT_KEY);
    let points: Vec<PathBuf> = points.into_iter().map(|(_, path)| path).collect();
    for (key, mount_point) in layers {
        // `<slot>/upper`, or `var-tmp/upper`.
        let opened =
            open_listed_at(dir_fd.as_raw_fd(), &key, Access::Open).and_then(|(slot, ..)| {
                open_listed_at(slot.as_raw_fd(), OsStr::new("upper"), Access::Open)
            });
        let Ok((top, pending, _)) = opened else {
            continue;
        };
        let _ = walk_tree(
            top,
            pending,
            Access::Open,
            &mut |_, _, relative, stat| {
                if exclude.iter().any(|dir| mount_point.join(relative).starts_with(dir)) {
                    return Ok(false);
                }
                if is_directory(stat) {
                    return Ok(true);
                }
                if !is_whiteout(stat) && !points.contains(&mount_point.join(relative)) {
                    count += 1;
                    if named.len() < NAMED_DISCARDS {
                        named.push(mount_point.join(relative));
                    }
                }
                Ok(false)
            },
            &mut |_, _| Ok(()),
        );
    }
    (count, named)
}

/// The layers the sandbox's setup recorded in the launch directory: each
/// with its key (the upper's slot, or `var-tmp`) and its mount point.
fn read_mounted(dir_fd: &OwnedFd) -> Vec<(OsString, PathBuf)> {
    try_read_mounted(dir_fd).unwrap_or_default()
}

/// [`read_mounted`], with the error when the record is missing or cannot be
/// read.
fn try_read_mounted(dir_fd: &OwnedFd) -> std::io::Result<Vec<(OsString, PathBuf)>> {
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let fd = openat(dir_fd.as_raw_fd(), OsStr::new(MOUNTED_FILE), flags, 0)?;
    let mut bytes = Vec::new();
    File::from(fd).read_to_end(&mut bytes)?;
    let fields: Vec<&[u8]> = bytes.split(|byte| *byte == 0).collect();
    Ok(fields
        .chunks_exact(2)
        .filter(|pair| {
            pair[0] == VAR_TMP_DIR.as_bytes()
                || pair[0] == MOUNT_POINT_KEY.as_bytes()
                || (!pair[0].is_empty() && pair[0].iter().all(u8::is_ascii_digit))
        })
        .map(|pair| {
            (
                OsStr::from_bytes(pair[0]).to_os_string(),
                PathBuf::from(OsStr::from_bytes(pair[1])),
            )
        })
        .collect())
}

/// Remove the layer directories under the root `root` whose launch is
/// gone: those whose lock this can take, and those without a lock file (or
/// with one that is not a regular file). A root that does not exist has
/// nothing to remove; one that is a link or another user's is left alone.
pub fn sweep_layer_root(root: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let root_fd = mount_api::open_directory_no_symlinks(root)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let stat = nix::sys::stat::fstat(root_fd.as_raw_fd()).map_err(io_error)?;
    if !is_directory(&stat) || stat.st_uid != nix::unistd::geteuid().as_raw() {
        return Ok(());
    }
    let root_lock = open_lock_at(root_fd.as_raw_fd(), true)?;
    flock(&root_lock, libc::LOCK_EX)?;
    let claimed = sweep_locked(&root_fd, root);
    drop(root_lock);
    take_back_claimed(&root_fd, root, claimed);
    Ok(())
}

/// A launch directory whose launcher is gone and whose worktree's commits
/// are not taken back yet, held by its own lock (another sweep then takes
/// it for a live launch and leaves it alone).
struct Claimed {
    name: OsString,
    dir_fd: OwnedFd,
    _lock: File,
}

/// Take back the commits of each `claimed` launch, then remove its
/// directory; one that still holds commits is kept.
fn take_back_claimed(root_fd: &OwnedFd, root: &Path, claimed: Vec<Claimed>) {
    for launch in claimed {
        let path = root.join(&launch.name);
        if git_take_back::take_back_and_report(&launch.dir_fd, &path, &launch.name).is_none() {
            continue;
        }
        // Removed under the root's lock, so that no sweep finds the
        // directory half removed (its lock file gone) and takes it back
        // again; one that cannot be locked stays for a later sweep.
        let _root_lock = match open_lock_at(root_fd.as_raw_fd(), true)
            .and_then(|file| flock(&file, libc::LOCK_EX).map(|()| file))
        {
            Ok(file) => file,
            Err(e) => {
                warn!(dir = %path.display(), error = %e, "cannot lock the layer root");
                continue;
            }
        };
        match remove_launch_dir(root_fd, &launch.name, &launch.dir_fd) {
            Ok(()) => info!(
                dir = %path.display(),
                "removed the home layer of a launch that is gone"
            ),
            Err(e) => warn!(
                dir = %path.display(),
                error = %e,
                "cannot remove a stale home layer"
            ),
        }
    }
}

/// [`sweep_layer_root`] with the root's lock held: the directories of
/// launches that are gone are removed, except those whose worktree's
/// commits are not taken back yet, which are claimed and returned.
fn sweep_locked(root_fd: &OwnedFd, root: &Path) -> Vec<Claimed> {
    let mut claimed = Vec::new();
    let Ok(names) = list_open(root_fd) else {
        return claimed;
    };
    for name in names {
        if name == LOCK_FILE {
            continue;
        }
        let Ok((dir_fd, ..)) = open_listed_at(root_fd.as_raw_fd(), &name, Access::Open) else {
            continue;
        };
        let (gone, held) = match open_lock_at(dir_fd.as_raw_fd(), false) {
            // Its launcher holds the lock while its sandbox lives.
            Ok(file) => match flock(&file, libc::LOCK_EX | libc::LOCK_NB) {
                Ok(()) => (true, Some(file)),
                Err(_) => (false, None),
            },
            Err(e) => (
                e.kind() == std::io::ErrorKind::NotFound
                    || e.kind() == std::io::ErrorKind::InvalidData,
                None,
            ),
        };
        if !gone {
            continue;
        }
        let path = root.join(&name);
        // A launch that ended without taking its worktree's commits back,
        // held by its lock: taken back after the root's lock is released.
        if git_take_back::pending(&dir_fd) {
            if let Some(lock) = held {
                claimed.push(Claimed {
                    name,
                    dir_fd,
                    _lock: lock,
                });
                continue;
            }
            // No lock (none, or not a regular file): a launch makes its lock
            // before anything else in its directory, so no launch made this
            // one. Nothing in it is taken back; it is removed.
            report(format_args!(
                "ah: {} holds a worktree record but no lock, so no launch made it; it is \
                 removed and nothing in it is taken back",
                path.display()
            ));
        }
        match remove_launch_dir(root_fd, &name, &dir_fd) {
            Ok(()) => info!(
                dir = %path.display(),
                "removed the home layer of a launch that is gone"
            ),
            Err(e) => warn!(
                dir = %path.display(),
                error = %e,
                "cannot remove a stale home layer"
            ),
        }
    }
    claimed
}

/// Create a fresh `<root>/<launch id>` with mode `0700`, its locked lock
/// file and its `var-tmp/{upper,work,merged}` (the upper with mode `1777`),
/// all relative to the root's descriptor. Returns the name, the directory's
/// descriptor and the lock.
fn create_launch_dir(root_fd: &OwnedFd) -> std::io::Result<(OsString, OwnedFd, File)> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    for attempt in 0..16u32 {
        let name = OsString::from(format!("{}-{nanos:x}-{attempt}", std::process::id()));
        match mkdirat(root_fd.as_raw_fd(), &name, PRIVATE_DIR_MODE) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
        let dir_fd = openat(root_fd.as_raw_fd(), &name, DIRECTORY_FLAGS, 0)?;
        let lock = open_lock_at(dir_fd.as_raw_fd(), true)?;
        flock(&lock, libc::LOCK_EX | libc::LOCK_NB)?;
        let var_tmp_name = OsStr::new(VAR_TMP_DIR);
        mkdirat(dir_fd.as_raw_fd(), var_tmp_name, PRIVATE_DIR_MODE)?;
        let var_tmp = openat(dir_fd.as_raw_fd(), var_tmp_name, DIRECTORY_FLAGS, 0)?;
        for part in ["upper", "work", "merged"] {
            mkdirat(var_tmp.as_raw_fd(), OsStr::new(part), PRIVATE_DIR_MODE)?;
        }
        let upper = openat(var_tmp.as_raw_fd(), OsStr::new("upper"), DIRECTORY_FLAGS, 0)?;
        fchmod(&upper, VAR_TMP_MODE)?;
        return Ok((name, dir_fd, lock));
    }
    let kind = std::io::ErrorKind::AlreadyExists;
    Err(std::io::Error::new(kind, "no free launch directory name"))
}

/// Open a directory for reading, never through a link.
const DIRECTORY_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// Open the layer root `root`, creating it and its parent (mode `0700`)
/// when missing, each relative to the directory above it and never through
/// a link: the directory above the parent is opened refusing a link in any
/// component. The parent and the root must be directories of `uid` with
/// mode `0700`, or the launch refuses (§5.4.3, "The layer directory").
fn open_layer_root(root: &Path, uid: u32) -> std::result::Result<OwnedFd, OpenFailure> {
    let no_parent =
        || OpenFailure::NoLayer(format!("the layer root {} has no parent", root.display()));
    let parent = root.parent().ok_or_else(no_parent)?;
    let base = parent.parent().ok_or_else(no_parent)?;
    if std::fs::symlink_metadata(base).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Err(OpenFailure::NoLayer(format!(
            "{} does not exist",
            base.display()
        )));
    }
    let base_fd = mount_api::open_directory_no_symlinks(base).map_err(|e| {
        OpenFailure::Refuse(format!(
            "the home layer directory {} cannot be opened without following a symbolic link \
             ({e}); give the layer root a path without one",
            base.display()
        ))
    })?;
    let parent_fd = open_private_child(&base_fd, parent, uid)?;
    open_private_child(&parent_fd, root, uid)
}

/// Create `path`'s last component in `dir` with mode `0700` when it is
/// missing, open it without following a link, and check that it is a
/// directory of `uid` with mode `0700`. An existing one that fails a check
/// is refused, never repaired: in a shared directory such as `/var/tmp`
/// another user may have made it.
fn open_private_child(
    dir: &OwnedFd,
    path: &Path,
    uid: u32,
) -> std::result::Result<OwnedFd, OpenFailure> {
    let name = path
        .file_name()
        .ok_or_else(|| OpenFailure::NoLayer(format!("{} has no last component", path.display())))?;
    let created = match mkdirat(dir.as_raw_fd(), name, PRIVATE_DIR_MODE) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(e) => {
            return Err(OpenFailure::NoLayer(format!(
                "cannot create {}: {e}",
                path.display()
            )));
        }
    };
    let fd = openat(dir.as_raw_fd(), name, DIRECTORY_FLAGS, 0).map_err(|e| {
        let what = format!("it cannot be opened as a directory without following a link ({e})");
        squatted(path, &what, uid)
    })?;
    if created {
        // The umask may have narrowed the mode.
        fchmod(&fd, PRIVATE_DIR_MODE).map_err(|e| {
            OpenFailure::NoLayer(format!("cannot set the mode of {}: {e}", path.display()))
        })?;
    }
    let stat = nix::sys::stat::fstat(fd.as_raw_fd())
        .map_err(|e| OpenFailure::NoLayer(format!("cannot examine {}: {e}", path.display())))?;
    if stat.st_uid != uid {
        return Err(squatted(
            path,
            &format!("it is owned by uid {}", stat.st_uid),
            uid,
        ));
    }
    let mode = stat.st_mode & 0o7777;
    if mode != PRIVATE_DIR_MODE {
        return Err(squatted(path, &format!("it has mode {mode:o}"), uid));
    }
    Ok(fd)
}

fn squatted(path: &Path, what: &str, uid: u32) -> OpenFailure {
    OpenFailure::Refuse(format!(
        "the home layer directory {} cannot be used: {what}. It must be a directory, not a \
         symbolic link, owned by uid {uid} with mode 0700. Remove it (an administrator must, \
         if another user owns it); the next launch creates it again. Until then, \
         {HOME_LAYER_DIR_ENV} can name a layer root of your own outside your homes",
        path.display()
    ))
}

/// Open `<dir>/.lock` without following a link and without blocking on a
/// FIFO, creating it (mode `0600`) when `create`; anything but a regular
/// file is refused with `InvalidData`.
fn open_lock_at(dir: RawFd, create: bool) -> std::io::Result<File> {
    let mode = if create {
        libc::O_RDWR | libc::O_CREAT
    } else {
        libc::O_RDONLY
    };
    let flags = mode | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let fd = openat(dir, OsStr::new(LOCK_FILE), flags, 0o600)?;
    let stat = nix::sys::stat::fstat(fd.as_raw_fd()).map_err(io_error)?;
    if stat.st_mode & libc::S_IFMT != libc::S_IFREG {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the lock is not a regular file",
        ));
    }
    Ok(File::from(fd))
}

fn flock(file: &File, operation: libc::c_int) -> std::io::Result<()> {
    // SAFETY: flock(2) on a descriptor this function borrows.
    if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn c_name(name: &OsStr) -> std::io::Result<CString> {
    CString::new(name.as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
}

/// `mkdirat(2)`: create `name` in `dir`, never through a link.
fn mkdirat(dir: RawFd, name: &OsStr, mode: libc::mode_t) -> std::io::Result<()> {
    let name = c_name(name)?;
    // SAFETY: a NUL-terminated name relative to a descriptor the caller holds.
    if unsafe { libc::mkdirat(dir, name.as_ptr(), mode) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// `openat(2)` with no mode, for the take-back's reads.
pub(super) fn open_at(dir: RawFd, name: &OsStr, flags: libc::c_int) -> std::io::Result<OwnedFd> {
    openat(dir, name, flags, 0)
}

/// `fstatat(2)` of `name` in `dir`, never through a link.
pub(super) fn stat_at(dir: RawFd, name: &OsStr) -> std::io::Result<nix::sys::stat::FileStat> {
    nix::sys::stat::fstatat(dir, name, nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW).map_err(io_error)
}

/// Write a new file `name` (mode `0600`) with `bytes` in the launch
/// directory `dir_fd`, never through a link and never over a file.
pub(super) fn write_launch_file(
    dir_fd: &OwnedFd,
    name: &OsStr,
    bytes: &[u8],
) -> std::io::Result<()> {
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let fd = openat(dir_fd.as_raw_fd(), name, flags, 0o600)?;
    File::from(fd).write_all(bytes)
}

/// Append `bytes` to the file `name` (made with mode `0600`) in the launch
/// directory `dir_fd`, never through a link.
pub(super) fn append_launch_file(
    dir_fd: &OwnedFd,
    name: &OsStr,
    bytes: &[u8],
) -> std::io::Result<()> {
    let flags = libc::O_WRONLY
        | libc::O_CREAT
        | libc::O_APPEND
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | libc::O_CLOEXEC;
    let fd = openat(dir_fd.as_raw_fd(), name, flags, 0o600)?;
    File::from(fd).write_all(bytes)
}

/// The home layers the setup recorded: each upper's slot and its mount
/// point. A missing record means no layer only while no upper holds anything
/// (the launch failed before its session); otherwise it is an error.
pub(super) fn read_layer_parts(dir_fd: &OwnedFd) -> std::io::Result<Vec<(OsString, PathBuf)>> {
    let is_slot = |key: &OsStr| !key.is_empty() && key.as_bytes().iter().all(u8::is_ascii_digit);
    let mut parts = match try_read_mounted(dir_fd) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            for slot in list_open(dir_fd)?.into_iter().filter(|name| is_slot(name)) {
                let slot = open_at(dir_fd.as_raw_fd(), &slot, flags)?;
                match open_at(slot.as_raw_fd(), OsStr::new("upper"), flags) {
                    Ok(upper) if list_open(&upper)?.is_empty() => {}
                    Err(none) if none.kind() == std::io::ErrorKind::NotFound => {}
                    Err(other) => return Err(other),
                    Ok(_) => return Err(e),
                }
            }
            Vec::new()
        }
        read => read?,
    };
    parts.retain(|(key, _)| is_slot(key));
    Ok(parts)
}

/// `openat(2)`: a new descriptor for `name` in `dir`.
fn openat(
    dir: RawFd,
    name: &OsStr,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> std::io::Result<OwnedFd> {
    let name = c_name(name)?;
    // SAFETY: a NUL-terminated name relative to a descriptor the caller
    // holds; returns a new descriptor or -1.
    let fd = unsafe { libc::openat(dir, name.as_ptr(), flags, mode) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn fchmod(fd: &OwnedFd, mode: libc::mode_t) -> std::io::Result<()> {
    // SAFETY: fchmod(2) on a descriptor this function borrows.
    if unsafe { libc::fchmod(fd.as_raw_fd(), mode) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// `Ok` when the filesystem of `dir` has the free space the layer needs.
fn check_free_space(dir: &Path) -> std::result::Result<(), String> {
    let (free, total) = free_and_total(dir)
        .map_err(|e| format!("cannot measure free space in {}: {e}", dir.display()))?;
    let floor = MIN_FREE_BYTES.max(total / 100 * MIN_FREE_PERCENT);
    if free < floor {
        return Err(format!(
            "{} has {free} bytes free, below the floor of {floor}",
            dir.display()
        ));
    }
    Ok(())
}

fn free_and_total(dir: &Path) -> std::io::Result<(u64, u64)> {
    let path = c_name(dir.as_os_str())?;
    // SAFETY: an all-zero statvfs is a valid value for statvfs(3) to fill.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is NUL-terminated and `stat` is valid for writing.
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // The field types differ between targets.
    #[allow(clippy::unnecessary_cast)]
    let (unit, free, total) = (
        stat.f_frsize as u64,
        stat.f_bavail as u64,
        stat.f_blocks as u64,
    );
    Ok((free.saturating_mul(unit), total.saturating_mul(unit)))
}

/// The filesystem type `path` lies on, from this process's mount table.
fn filesystem_type(path: &Path) -> Option<String> {
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    mount_api::filesystem_type_of(&mount_api::mount_table(&mountinfo), path)
}

/// The disk space the tree open at `top` takes, on its own filesystem and
/// without following a link (see [`walk_tree`]). A directory the session
/// made unreadable is opened for the walk and given its mode back.
fn tree_size(top: OwnedFd) -> u64 {
    let Ok(stat) = nix::sys::stat::fstat(top.as_raw_fd()) else {
        return 0;
    };
    let device = stat.st_dev;
    let blocks = |stat: &nix::sys::stat::FileStat| {
        u64::try_from(stat.st_blocks).unwrap_or_default().saturating_mul(512)
    };
    let mut total = blocks(&stat);
    let Ok(pending) = list_open(&top) else {
        return total;
    };
    let _ = walk_tree(
        top,
        pending,
        Access::Peek,
        &mut |_, _, _, stat| {
            total = total.saturating_add(blocks(stat));
            Ok(stat.st_dev == device)
        },
        &mut |_, _| Ok(()),
    );
    total
}

/// Remove the tree at `dir` by path (an entry to [`remove_launch_dir`] for
/// the git take-back's scratch directory and the tests): never through a
/// symbolic link anywhere in it.
pub(crate) fn remove_tree(dir: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(meta) if !meta.is_dir() => return std::fs::remove_file(dir),
        Ok(_) => {}
    }
    let parent = dir.parent().unwrap_or(Path::new("/"));
    let name = dir
        .file_name()
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let parent_fd = openat(
        libc::AT_FDCWD,
        parent.as_os_str(),
        libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
        0,
    )?;
    let (dir_fd, ..) = open_listed_at(parent_fd.as_raw_fd(), name, Access::Open)?;
    remove_launch_dir(&parent_fd, name, &dir_fd)
}

/// Remove the directory `dir_fd`, named `name` in `parent`, with its
/// contents, through its descriptor and without following a symbolic link
/// anywhere in it (see [`walk_tree`]), making each directory accessible to
/// its owner first: overlayfs makes its work directory with mode `000`,
/// and a session may leave a directory in its layer unreadable. A link
/// swapped in for a directory is removed, never followed. The name is
/// removed from `parent` only while it still names `dir_fd`.
fn remove_launch_dir(parent: &OwnedFd, name: &OsStr, dir_fd: &OwnedFd) -> std::io::Result<()> {
    let top = dir_fd.try_clone()?;
    let pending = list_open(&top)?;
    let walked = walk_tree(
        top,
        pending,
        Access::Open,
        &mut |parent, name, _, stat| {
            if is_directory(stat) {
                // An empty one goes without being opened: the overlay's
                // `work/work`, made by the kernel as the sandbox's root
                // (another host uid with a subordinate-id map), mode 0.
                return Ok(unlinkat(parent, name, true).is_err());
            }
            unlinkat(parent, name, false)?;
            Ok(false)
        },
        &mut |parent, name| unlinkat(parent, name, true),
    );
    let link_safe = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let named = openat(parent.as_raw_fd(), name, link_safe, 0).and_then(|fd| identity(&fd));
    if named? != identity(dir_fd)? {
        return walked.and(Err(std::io::Error::other(
            "the launch directory's name no longer names it; the name is left",
        )));
    }
    let removed = unlinkat(parent.as_raw_fd(), name, true);
    walked.and(removed)
}

fn identity(fd: &OwnedFd) -> std::io::Result<(u64, u64)> {
    let stat = nix::sys::stat::fstat(fd.as_raw_fd()).map_err(io_error)?;
    Ok((stat.st_dev, stat.st_ino))
}

fn unlinkat(dir: RawFd, name: &OsStr, directory: bool) -> std::io::Result<()> {
    let name = c_name(name)?;
    let flags = if directory { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: a NUL-terminated name relative to a descriptor the caller holds.
    if unsafe { libc::unlinkat(dir, name.as_ptr(), flags) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn io_error(errno: nix::errno::Errno) -> std::io::Error {
    std::io::Error::from_raw_os_error(errno as i32)
}

fn is_directory(stat: &nix::sys::stat::FileStat) -> bool {
    stat.st_mode & libc::S_IFMT == libc::S_IFDIR
}

/// An overlayfs whiteout: the record of a deletion, a character device
/// with device number 0.
pub(super) fn is_whiteout(stat: &nix::sys::stat::FileStat) -> bool {
    stat.st_mode & libc::S_IFMT == libc::S_IFCHR && stat.st_rdev == 0
}

/// How a walk treats a directory its owner cannot read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    /// Give it mode `0700`, for good (the tree is being removed).
    Open,
    /// Give it mode `0700` while its entries are listed and visited, then
    /// its mode back (the tree is in use).
    Peek,
}

/// A directory opened with [`Access::Peek`] whose owner could not read it.
/// Dropping this gives it its mode back. It lives as long as the walk visits
/// the entries: examining one needs search permission on the directory, also
/// through an open descriptor.
struct RestoreMode {
    /// The directory (`O_PATH`), so that its name no longer matters.
    reference: OwnedFd,
    mode: libc::mode_t,
}

impl Drop for RestoreMode {
    fn drop(&mut self) {
        // A mode somebody else set meanwhile stays.
        let ours = nix::sys::stat::fstat(self.reference.as_raw_fd())
            .is_ok_and(|stat| stat.st_mode & 0o7777 == 0o700);
        if ours {
            let path = format!("/proc/self/fd/{}", self.reference.as_raw_fd());
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(self.mode));
        }
    }
}

/// One open directory of a [`walk_tree`]: its descriptor, its name in its
/// parent, its path below the walk's top, and the entries not visited yet.
struct WalkFrame {
    fd: OwnedFd,
    name: OsString,
    relative: PathBuf,
    pending: Vec<OsString>,
    /// Gives the directory its mode back once the frame is done.
    _restore: Option<RestoreMode>,
}

/// A depth-first walk of the tree open at `top`, whose entries are
/// `pending`, that never follows a symbolic link: every entry is examined
/// (`fstatat`, `AT_SYMLINK_NOFOLLOW`) and every directory opened
/// (`O_NOFOLLOW`) relative to its parent's descriptor, so a link swapped in
/// for a directory is seen as the link it is. `entry` runs on each entry
/// with its parent's descriptor, its name and its path below `top`, and
/// returns whether to descend into it (a directory); `done` runs on a
/// directory's parent's descriptor and its name once its entries were
/// visited. The first error is returned once the rest of the tree was
/// walked. Iterative; the depth is bounded by the open descriptor limit.
fn walk_tree(
    top: OwnedFd,
    pending: Vec<OsString>,
    access: Access,
    entry: &mut dyn FnMut(RawFd, &OsStr, &Path, &nix::sys::stat::FileStat) -> std::io::Result<bool>,
    done: &mut dyn FnMut(RawFd, &OsStr) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use nix::fcntl::AtFlags;
    let mut first_error: Option<std::io::Error> = None;
    let mut stack = vec![WalkFrame {
        fd: top,
        name: OsString::new(),
        relative: PathBuf::new(),
        pending,
        _restore: None,
    }];
    while let Some(frame) = stack.last_mut() {
        let Some(name) = frame.pending.pop() else {
            let finished = stack.pop().expect("the stack is not empty");
            if let Some(parent) = stack.last() {
                if let Err(e) = done(parent.fd.as_raw_fd(), &finished.name) {
                    first_error.get_or_insert(e);
                }
            }
            continue;
        };
        let parent = frame.fd.as_raw_fd();
        let relative = frame.relative.join(&name);
        let stat =
            match nix::sys::stat::fstatat(parent, name.as_os_str(), AtFlags::AT_SYMLINK_NOFOLLOW) {
                Ok(stat) => stat,
                Err(e) => {
                    first_error.get_or_insert(io_error(e));
                    continue;
                }
            };
        let descend = match entry(parent, &name, &relative, &stat) {
            Ok(descend) => descend && is_directory(&stat),
            Err(e) => {
                first_error.get_or_insert(e);
                false
            }
        };
        if !descend {
            continue;
        }
        match open_listed_at(parent, &name, access) {
            Ok((fd, pending, restore)) => stack.push(WalkFrame {
                fd,
                name,
                relative,
                pending,
                _restore: restore,
            }),
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    match first_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Open the directory `name` in `parent` for reading, never through a
/// link, and list it. The directory is first opened as a bare reference
/// (`O_PATH`, which needs no permission on it), given mode `0700` through
/// that reference when its owner could not read it, and then opened and
/// listed through it, so all of this reaches the same directory whatever
/// happens to the name meanwhile; with [`Access::Peek`] it gets its mode
/// back when the returned [`RestoreMode`] is dropped.
fn open_listed_at(
    parent: RawFd,
    name: &OsStr,
    access: Access,
) -> std::io::Result<(OwnedFd, Vec<OsString>, Option<RestoreMode>)> {
    let reference = openat(
        parent,
        name,
        libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        0,
    )?;
    let path = PathBuf::from(format!("/proc/self/fd/{}", reference.as_raw_fd()));
    let mut restore = None;
    if let Ok(stat) = nix::sys::stat::fstat(reference.as_raw_fd()) {
        let mode = stat.st_mode & 0o7777;
        if mode & 0o700 != 0o700
            && std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).is_ok()
            && access == Access::Peek
        {
            restore = Some(mode);
        }
    }
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    // `path` goes through the reference: the guard keeps it open, or this
    // function does until it returns. From here on a failure drops the guard
    // too, and so gives the directory its mode back.
    let (restore, _reference) = match restore {
        Some(mode) => (Some(RestoreMode { reference, mode }), None),
        None => (None, Some(reference)),
    };
    let fd = openat(libc::AT_FDCWD, path.as_os_str(), flags, 0)?;
    let names = list_open(&fd)?;
    Ok((fd, names, restore))
}

/// The entry names of the open directory `fd`.
pub(super) fn list_open(fd: &OwnedFd) -> std::io::Result<Vec<OsString>> {
    std::fs::read_dir(format!("/proc/self/fd/{}", fd.as_raw_fd()))?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect()
}

/// A pidfd for `pid` (`pidfd_open(2)`, Linux 5.3; overlayfs's `userxattr`,
/// which the layer needs, came in 5.11).
fn pidfd_open(pid: nix::unistd::Pid) -> std::io::Result<OwnedFd> {
    // SAFETY: pidfd_open(2) with a PID and no flags.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid.as_raw(), 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let fd =
        RawFd::try_from(fd).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
    // SAFETY: the syscall returned a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The real subdirectories of `dir` (never a symbolic link), for
/// [`policy::split_home_layer`].
fn subdirectories(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default()
}

/// The mount points of this process's mount table, read before the sandbox
/// mounts anything: in the sandbox's user namespace every one is locked.
pub(crate) fn host_mount_table() -> Result<Vec<(PathBuf, String)>> {
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|e| Error::Execution(format!("read /proc/self/mountinfo: {e}")))?;
    Ok(mount_api::mount_table(&mountinfo))
}

/// `grants`, each also in its resolved form: a home is resolved, and a
/// grant named through a link is mounted at its target.
pub(super) fn with_resolved(grants: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut all = grants.clone();
    for grant in grants {
        let resolved = super::fs_policy::resolved(&grant);
        if !all.contains(&resolved) {
            all.push(resolved);
        }
    }
    all
}

/// `items` joined with ", ", at most `limit` of them and the number left.
fn some_of(items: &[String], limit: usize) -> String {
    let mut text = items.iter().take(limit).cloned().collect::<Vec<_>>().join(", ");
    if items.len() > limit {
        text.push_str(&format!(" and {} more", items.len() - limit));
    }
    text
}

/// Print, on the launcher's standard error, one line for each home that a
/// host mount below it splits (§5.4.3, "Mount order"): the mounts, and the
/// directories whose own files stay read-only.
pub(crate) fn report_split_homes(homes: &[PathBuf], grants: &[PathBuf]) {
    let Ok(table) = host_mount_table() else {
        return;
    };
    let points: Vec<PathBuf> = table.into_iter().map(|(point, _)| point).collect();
    let grants = with_resolved(grants.to_vec());
    let mut stderr = std::io::stderr().lock();
    for home in homes {
        let nested = homes.iter().any(|outer| outer != home && home.starts_with(outer));
        if nested || home.starts_with("/tmp") || home.starts_with("/dev/shm") {
            continue;
        }
        let parts = policy::split_home_layer(home, &points, &grants, &subdirectories);
        if parts.kept_read_only.is_empty() {
            continue;
        }
        let below: Vec<String> = points
            .iter()
            .filter(|point| point.starts_with(home) && *point != home)
            .map(|point| point.display().to_string())
            .collect();
        let kept: Vec<String> =
            parts.kept_read_only.iter().map(|dir| dir.display().to_string()).collect();
        let _ = writeln!(
            stderr,
            "ah: host mounts lie below the home {} ({}); the files directly in {} stay \
             read-only in this sandbox, and the rest of the home gets its layer",
            home.display(),
            below.join(", "),
            some_of(&kept, 4)
        );
        info!(home = %home.display(), mounts = ?below, kept_read_only = ?kept, "home layer split");
    }
}

/// What [`ProcessManager::mount_home_layers`] laid, for the private
/// `/var/tmp` and the record the launcher reads.
pub(super) struct LaidHomeLayers {
    /// The launch directory, opened before the layer root is hidden.
    dir: OwnedFd,
    /// The upper's slot and the mount point of each mounted layer.
    parts: Vec<(usize, PathBuf)>,
    /// A clone of `<launch dir>/var-tmp`, taken before the root is hidden.
    var_tmp: Option<OwnedFd>,
    var_tmp_mounted: bool,
    /// The launcher's user's ids in this namespace ([`launcher_ids`]).
    launcher: Option<(u32, u32)>,
    /// The files made in the private `/var/tmp` as mount points.
    var_tmp_points: Vec<PathBuf>,
}

impl LaidHomeLayers {
    /// The writable areas for the seal: the layers and the private
    /// `/var/tmp`. Never carried across a hide.
    pub(super) fn writable_areas(&self) -> Vec<PathBuf> {
        self.parts.iter().map(|(_, part)| part.clone()).collect()
    }

    /// The private areas mounted with the layers: the private `/var/tmp`,
    /// once it is mounted.
    pub(super) fn private_areas(&self) -> Vec<PathBuf> {
        if self.var_tmp_mounted {
            vec![PathBuf::from(VAR_TMP)]
        } else {
            Vec::new()
        }
    }

    /// Record the mounted layers in the launch directory, for the
    /// launcher's limits and its end-of-session line. A failure leaves the
    /// layer without them, with a warning.
    pub(super) fn record(&self) {
        let mut text: Vec<u8> = Vec::new();
        let mut field = |bytes: &[u8]| {
            text.extend_from_slice(bytes);
            text.push(0);
        };
        for (slot, part) in &self.parts {
            field(slot.to_string().as_bytes());
            field(part.as_os_str().as_bytes());
        }
        if self.var_tmp_mounted {
            field(VAR_TMP_DIR.as_bytes());
            field(VAR_TMP.as_bytes());
        }
        for point in &self.var_tmp_points {
            field(MOUNT_POINT_KEY.as_bytes());
            field(point.as_os_str().as_bytes());
        }
        let flags =
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let written = as_launcher_user(self.launcher, || {
            openat(self.dir.as_raw_fd(), OsStr::new(MOUNTED_FILE), flags, 0o600)
                .and_then(|fd| File::from(fd).write_all(&text))
        });
        if let Err(e) = written {
            warn!(error = %e, "cannot record the home layers; their limits and report are off");
        }
    }
}

/// Create `<slot>/upper` and `<slot>/work` in the launch directory `dir`,
/// one level at a time and never through a link.
fn make_layer_dirs(dir: &OwnedFd, slot: &OsStr) -> std::io::Result<()> {
    mkdirat(dir.as_raw_fd(), slot, PRIVATE_DIR_MODE)?;
    let slot_fd = openat(
        dir.as_raw_fd(),
        slot,
        libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        0,
    )?;
    mkdirat(slot_fd.as_raw_fd(), OsStr::new("upper"), PRIVATE_DIR_MODE)?;
    mkdirat(slot_fd.as_raw_fd(), OsStr::new("work"), PRIVATE_DIR_MODE)
}

/// The launcher's user's uid and gid in this user namespace, from
/// `/proc/self/{uid,gid}_map`; `None` when either is not mapped. With a
/// subordinate-id map the namespace's root is another host uid: what it
/// made in the launch directory the launcher could neither read nor
/// remove.
pub(super) fn launcher_ids(host_uid: u32, host_gid: u32) -> Option<(u32, u32)> {
    fn inside(map: &str, host: u32) -> Option<u32> {
        let text = std::fs::read_to_string(map).ok()?;
        let host = u64::from(host);
        text.lines().find_map(|line| {
            let mut fields = line.split_whitespace().map(|field| field.parse::<u64>().ok());
            let (inner, start, count) = (fields.next()??, fields.next()??, fields.next()??);
            (start..start.saturating_add(count))
                .contains(&host)
                .then(|| u32::try_from(inner + (host - start)).ok())
                .flatten()
        })
    }
    Some((
        inside("/proc/self/uid_map", host_uid)?,
        inside("/proc/self/gid_map", host_gid)?,
    ))
}

/// Run `f` with this thread's filesystem uid and gid set to `ids` (the
/// launcher's user's, [`launcher_ids`]), so what it creates belongs to
/// that user on the host; then set them back. `None` runs `f` as it is.
fn as_launcher_user<T>(ids: Option<(u32, u32)>, f: impl FnOnce() -> T) -> T {
    let Some((uid, gid)) = ids else {
        return f();
    };
    // SAFETY: setfsgid(2) and setfsuid(2) change only this thread's
    // filesystem ids; the setup's root may set any mapped id.
    let (old_gid, old_uid) = unsafe { (libc::setfsgid(gid), libc::setfsuid(uid)) };
    // Both return the previous id even when they refuse: an invalid id
    // (-1) reads the current one back.
    // SAFETY: as above; -1 changes nothing.
    let now = unsafe {
        (
            libc::setfsgid(libc::gid_t::MAX),
            libc::setfsuid(libc::uid_t::MAX),
        )
    };
    if now != (gid as libc::c_int, uid as libc::c_int) {
        warn!(
            uid,
            gid, "cannot take the launcher's filesystem ids; the layer may not be removable"
        );
    }
    let result = f();
    // SAFETY: as above; the previous ids are given back.
    unsafe {
        libc::setfsuid(old_uid as libc::uid_t);
        libc::setfsgid(old_gid as libc::gid_t);
    }
    result
}

impl ProcessManager {
    /// Lay the planned home layers (§5.4.3, "Mount order"), carrying the
    /// sandbox's own mounts and the endpoints it is handed below each across
    /// it, and clone the private `/var/tmp`'s source. `host_mounts` is the mount table read before
    /// the sandbox mounted anything. `None` without a layer. A part the
    /// kernel refuses, or one on a network filesystem, stays sealed, with a
    /// warning.
    pub(super) fn mount_home_layers(
        &self,
        plan: &WritePlan,
        layer: Option<&PreparedHomeLayer>,
        host_mounts: &[(PathBuf, String)],
        launcher: Option<(u32, u32)>,
    ) -> Result<Option<LaidHomeLayers>> {
        let Some(layer) = layer else {
            return Ok(None);
        };
        let dir = mount_api::open_directory_no_symlinks(&layer.dir)
            .map_err(|e| Error::Execution(format!("open the home layer directory: {e}")))?;
        // Overlayfs gives a socket an inode of its own, so a `connect(2)`
        // through a layer reaches no listener (`ECONNREFUSED`): the endpoint
        // directories are carried across the layers as they are across the
        // private `/tmp`, and sealed read-only last
        // ([`ProcessManager::apply_sealing`]).
        let mut carry = with_resolved(self.sandbox_mount_targets());
        carry.extend(plan.ipc_endpoint_dirs.iter().map(|dir| super::fs_policy::resolved(dir)));
        carry.extend(super::fs_policy::transition_sockets(plan));
        let mount_points: Vec<PathBuf> =
            host_mounts.iter().map(|(point, _)| point.clone()).collect();
        let mut parts_laid: Vec<(usize, PathBuf)> = Vec::new();
        let mut slot = 0usize;
        for home in &plan.home_layers {
            if !home.is_dir() {
                continue;
            }
            let parts = policy::split_home_layer(home, &mount_points, &carry, &subdirectories);
            for kept in &parts.kept_read_only {
                let below: Vec<String> = mount_points
                    .iter()
                    .filter(|point| point.starts_with(kept) && *point != kept)
                    .map(|point| point.display().to_string())
                    .collect();
                warn!(
                    dir = %kept.display(),
                    mounts = %some_of(&below, 4),
                    "home layer: host mounts lie below this directory; its own files stay \
                     read-only"
                );
            }
            for part in parts.layers {
                if let Some(fstype) = mount_api::filesystem_type_of(host_mounts, &part)
                    .filter(|fstype| gets_no_layer(fstype))
                {
                    warn!(
                        path = %part.display(),
                        %fstype,
                        "home layer: this part lies on a network or FUSE filesystem and stays \
                         read-only"
                    );
                    continue;
                }
                let this_slot = slot;
                slot += 1;
                let slot_name = OsString::from(this_slot.to_string());
                as_launcher_user(launcher, || make_layer_dirs(&dir, &slot_name))
                    .map_err(|e| Error::Execution(format!("create home layer directories: {e}")))?;
                let slot_path = layer.dir.join(&slot_name);
                let carried = self.clone_mounts_under(&part, &carry)?;
                match mount_api::mount_overlay_on_itself(
                    &part,
                    &slot_path.join("upper"),
                    &slot_path.join("work"),
                ) {
                    Ok(()) => {
                        Self::reattach(carried)?;
                        debug!(path = %part.display(), "home layer mounted");
                        parts_laid.push((this_slot, part));
                    }
                    // The clones are dropped; the mounts they copied are
                    // still in place, and the part is sealed with the tree.
                    Err(e) => warn!(
                        path = %part.display(),
                        error = %e,
                        "home layer refused; this part of the home stays read-only"
                    ),
                }
            }
        }
        info!(layers = ?parts_laid, "home layers mounted");
        let var_tmp = self.prepare_private_var_tmp(plan, layer)?;
        Ok(Some(LaidHomeLayers {
            dir,
            parts: parts_laid,
            var_tmp,
            var_tmp_mounted: false,
            launcher,
            var_tmp_points: Vec::new(),
        }))
    }

    /// What the private `/var/tmp` carries: the sandbox's own mounts below
    /// it (grants, read-only binds, endpoint directories) and the writable
    /// areas there, never a home (the caller refuses one first).
    fn var_tmp_carry(&self, plan: &WritePlan) -> Vec<PathBuf> {
        let mut carry = self.sandbox_mount_targets();
        carry.extend(plan.ipc_endpoint_dirs.iter().cloned());
        carry.extend(self.config.agentharborfs_interpose_runtime_dir.iter().map(PathBuf::from));
        carry.extend(plan.writable.iter().filter(|area| !plan.home_layers.contains(area)).cloned());
        with_resolved(carry)
    }

    /// Mount the private `/var/tmp`'s overlay at `<launch dir>/var-tmp/merged`
    /// and clone it, before the layer root (and the launch directory with
    /// it) is hidden; `None`, with a warning, where `/var/tmp` stays sealed
    /// (§5.4.3, "Mount order", step 4).
    fn prepare_private_var_tmp(
        &self,
        plan: &WritePlan,
        layer: &PreparedHomeLayer,
    ) -> Result<Option<OwnedFd>> {
        let target = Path::new(VAR_TMP);
        if !std::fs::symlink_metadata(target).is_ok_and(|meta| meta.is_dir()) {
            warn!("/var/tmp is missing or a symbolic link; it stays read-only");
            return Ok(None);
        }
        // The re-open of `/var/tmp` is recursive: a home there would bring
        // its host directories with it.
        if let Some(home) = plan
            .home_layers
            .iter()
            .find(|home| home.starts_with(target) || target.starts_with(home))
        {
            warn!(
                home = %home.display(),
                "a home lies below /var/tmp or holds it; /var/tmp stays read-only"
            );
            return Ok(None);
        }
        if self.var_tmp_carry(plan).iter().any(|path| path == target) {
            debug!("/var/tmp is granted; no private /var/tmp");
            return Ok(None);
        }
        let base = layer.dir.join(VAR_TMP_DIR);
        let merged = base.join("merged");
        // A refusal (a root whose path an overlay cannot name) leaves
        // `/var/tmp` sealed, as a refused part leaves its home.
        let mounted =
            mount_api::mount_overlay_on_itself(&merged, &base.join("upper"), &base.join("work"))
                .and_then(|()| mount_api::clone_tree(&merged));
        match mounted {
            Ok(tree) => Ok(Some(tree)),
            Err(e) => {
                warn!(error = %e, "no private /var/tmp; it stays read-only");
                Ok(None)
            }
        }
    }

    /// Mount the private `/var/tmp` (§5.4.3, "Mount order", step 4) after
    /// the layer roots are hidden, carrying the sandbox's own mounts below
    /// it across it.
    pub(super) fn mount_private_var_tmp(
        &self,
        plan: &WritePlan,
        laid: &mut LaidHomeLayers,
    ) -> Result<()> {
        let Some(tree) = laid.var_tmp.take() else {
            return Ok(());
        };
        let target = Path::new(VAR_TMP);
        let carried = self.clone_mounts_under(target, &self.var_tmp_carry(plan))?;
        mount_api::attach_tree(&tree, target)
            .map_err(|e| Error::Execution(format!("mount the private /var/tmp: {e}")))?;
        // The lower is empty, so the mount points are made in the upper.
        laid.var_tmp_points = carried
            .iter()
            .filter_map(|mount| mount.file_target().map(Path::to_path_buf))
            .collect();
        let targets: Vec<PathBuf> =
            carried.iter().map(|mount| mount.target().to_path_buf()).collect();
        as_launcher_user(laid.launcher, || Self::reattach(carried))?;
        // The directories made for the carried mounts are the workload's
        // user's: pinned, so no rename moves a carried endpoint or bind away
        // and puts the workload's own in its place.
        for ancestor in super::fs_policy::ancestors_outermost_first(&targets)
            .into_iter()
            .filter(|ancestor| ancestor.starts_with(target) && ancestor != target)
        {
            mount_api::bind_onto_itself(&ancestor).map_err(|e| {
                let ancestor = ancestor.display();
                Error::Execution(format!("pin {ancestor} in the private /var/tmp: {e}"))
            })?;
        }
        laid.var_tmp_mounted = true;
        debug!("private /var/tmp mounted");
        Ok(())
    }

    /// Hide the layer roots (§5.4.3) in every sandbox with its own mount
    /// tree, whether it lays a layer or not: no session reaches the layers
    /// on disk, its own or another's. A launch never grants a directory
    /// below a root (`open_home_layer` refuses it), and the hide carries
    /// nothing across.
    pub(super) fn hide_home_layer_roots(
        &self,
        roots: &[PathBuf],
        launcher: Option<(u32, u32)>,
    ) -> Result<()> {
        // Owned by the launcher's user, as the root it covers: a nested
        // launch then finds a root of its own that it cannot write (no
        // layer), not one of "another user" (a refusal).
        let options = match launcher {
            Some((uid, gid)) => format!("size=1m,mode=0700,uid={uid},gid={gid}"),
            None => "size=1m,mode=0700".to_string(),
        };
        // Never through a link: one another user put in `/var/tmp` would
        // aim the cover elsewhere, and a root reached through one holds no
        // layer ([`HomeLayerSession::open`] refuses it).
        let real_directory =
            |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
        for root in roots {
            if !root.parent().is_some_and(real_directory) || !real_directory(root) {
                continue;
            }
            mount_api::mount_tmpfs(root, &options)
                .map_err(|e| Error::Execution(format!("hide {}: {e}", root.display())))?;
        }
        Ok(())
    }
}

/// Print, on the launcher's standard error, that the launch's homes get no
/// layer and why: their writes, and those in `/var/tmp`, fail with
/// "read-only file system".
pub(crate) fn report_no_layer(homes: &[PathBuf], why: &str) {
    let names: Vec<String> = homes.iter().map(|home| home.display().to_string()).collect();
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(
        stderr,
        "ah: no home layer for {} ({why}); writes there and in /var/tmp fail with \
         \"read-only file system\"",
        names.join(", ")
    );
    warn!(?homes, %why, "no home layer; the homes stay read-only");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt as _;

    fn scratch() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("ah-home-layer-unit-")
            .tempdir_in("/var/tmp")
            .expect("scratch dir")
    }

    fn config(root: PathBuf) -> HomeLayerConfig {
        HomeLayerConfig::new(root)
    }

    /// The removal reaches into directories with mode 000 (overlayfs's work
    /// directory) and does not follow a link out of the tree.
    #[test]
    fn remove_tree_handles_closed_dirs_and_links() {
        let scratch = scratch();
        let outside = scratch.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("keep"), "x").unwrap();
        let tree = scratch.path().join("tree");
        std::fs::create_dir_all(tree.join("a/b")).unwrap();
        std::fs::write(tree.join("a/b/f"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, tree.join("a/link")).unwrap();
        std::fs::set_permissions(tree.join("a/b"), std::fs::Permissions::from_mode(0o0)).unwrap();
        std::fs::set_permissions(tree.join("a"), std::fs::Permissions::from_mode(0o0)).unwrap();
        remove_tree(&tree).unwrap();
        assert!(!tree.exists());
        assert!(outside.join("keep").exists());
    }

    /// A layer root inside a home or a grant, or a home inside it, gives no
    /// layer; it does not refuse the launch.
    #[test]
    fn layer_root_must_lie_outside_homes_and_grants() {
        let scratch = scratch();
        let home = scratch.path().join("home");
        std::fs::create_dir(&home).unwrap();
        for (root, homes) in [
            (home.join("p/layers"), vec![home.clone()]),
            (
                scratch.path().join("layers"),
                vec![scratch.path().to_path_buf()],
            ),
        ] {
            let opened = HomeLayerSession::open(&config(root), &homes, &[]);
            assert!(matches!(opened, Err(OpenFailure::NoLayer(_))));
        }
        let root = scratch.path().join("p/layers");
        assert!(HomeLayerSession::open(&config(root.clone()), &[], &[home.join("x")]).is_ok());
        let opened = HomeLayerSession::open(&config(root), &[], &[scratch.path().join("p")]);
        assert!(matches!(opened, Err(OpenFailure::NoLayer(_))));
    }

    /// A root another user could have prepared refuses the launch: a
    /// directory open to others, a link at the root or at its parent; the
    /// message names the path. Nothing is created through the link.
    #[test]
    fn a_squatted_layer_root_refuses_the_launch() {
        let scratch = scratch();
        let open_dir = scratch.path().join("open");
        std::fs::create_dir(&open_dir).unwrap();
        std::fs::set_permissions(&open_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let opened = HomeLayerSession::open(&config(open_dir.join("layers")), &[], &[]);
        match opened {
            Err(OpenFailure::Refuse(why)) => {
                assert!(why.contains(&open_dir.display().to_string()), "{why}");
                assert!(why.contains("mode 755"), "{why}");
            }
            other => panic!("expected a refusal, got {:?}", other.err()),
        }
        let target = scratch.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
        let parent = scratch.path().join("parent");
        std::os::unix::fs::symlink(&target, &parent).unwrap();
        let opened = HomeLayerSession::open(&config(parent.join("layers")), &[], &[]);
        assert!(matches!(opened, Err(OpenFailure::Refuse(_))));
        let real_parent = scratch.path().join("real");
        std::fs::create_dir(&real_parent).unwrap();
        std::fs::set_permissions(&real_parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&target, real_parent.join("layers")).unwrap();
        let opened = HomeLayerSession::open(&config(real_parent.join("layers")), &[], &[]);
        assert!(matches!(opened, Err(OpenFailure::Refuse(_))));
        let made = std::fs::read_dir(&target).unwrap().count();
        assert_eq!(made, 0, "nothing is made through a link");
    }

    /// The directory exists, private, with a private `/var/tmp` of mode
    /// `1777`, while the session is held, and is gone when it is dropped; a
    /// directory whose lock nobody holds, one without a lock and one whose
    /// lock is a FIFO are swept by the next launch without blocking it, one
    /// whose lock is held is kept.
    #[test]
    fn launch_dir_lives_with_the_session_and_stale_ones_are_swept() {
        let scratch = scratch();
        std::fs::set_permissions(scratch.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let config = config(scratch.path().join("layers"));
        let held = HomeLayerSession::open(&config, &[], &[]).unwrap();
        let dir = held.prepared().dir.clone();
        assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o7777, 0o700);
        let var_tmp = std::fs::metadata(dir.join(VAR_TMP_DIR)).unwrap();
        assert_eq!(var_tmp.mode() & 0o7777, 0o700);
        let upper = std::fs::metadata(dir.join(VAR_TMP_DIR).join("upper")).unwrap();
        assert_eq!(upper.mode() & 0o7777, 0o1777);
        for part in ["work", "merged"] {
            assert!(dir.join(VAR_TMP_DIR).join(part).is_dir(), "var-tmp/{part}");
        }
        // Crashed launches: an unheld lock, no lock, a FIFO for a lock.
        let crashed = config.root.join("1-dead-0");
        std::fs::create_dir_all(crashed.join("0/upper")).unwrap();
        std::fs::write(crashed.join(LOCK_FILE), "").unwrap();
        let unlocked = config.root.join("2-dead-0");
        std::fs::create_dir_all(&unlocked).unwrap();
        let fifo = config.root.join("3-dead-0");
        std::fs::create_dir_all(&fifo).unwrap();
        let fifo_lock = CString::new(fifo.join(LOCK_FILE).as_os_str().as_bytes()).unwrap();
        // SAFETY: mkfifo(3) on a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo_lock.as_ptr(), 0o600) }, 0);
        let second = HomeLayerSession::open(&config, &[], &[]).unwrap();
        assert!(!crashed.exists());
        assert!(!unlocked.exists());
        assert!(!fifo.exists());
        assert!(dir.exists(), "a live launch's layer is never swept");
        drop(held);
        assert!(!dir.exists());
        drop(second);
    }

    /// The filesystems a home layer is not laid on: the network ones, the
    /// shared and FUSE ones (every `fuse.<name>`); local disk filesystems get
    /// a layer.
    #[test]
    fn network_and_fuse_homes_get_no_layer() {
        for fstype in [
            "nfs",
            "nfs4",
            "cifs",
            "smb3",
            "smbfs",
            "9p",
            "virtiofs",
            "ceph",
            "glusterfs",
            "afs",
            "lustre",
            "fuse",
            "fuseblk",
            "fuse.sshfs",
            "fuse.bindfs",
            "fuse.mergerfs",
            "fuse.rclone",
            "fuse.gocryptfs",
            "fuse.glusterfs",
        ] {
            assert!(gets_no_layer(fstype), "{fstype} would get a layer");
        }
        for fstype in [
            "ext4", "xfs", "btrfs", "zfs", "f2fs", "bcachefs", "tmpfs", "fusectl",
        ] {
            assert!(!gets_no_layer(fstype), "{fstype} would get no layer");
        }
    }

    /// A launch directory with a worktree record but no lock was made by no
    /// launch (a launch locks its directory before anything else in it): a
    /// sweep removes it, and takes nothing in it back (§5.4.3).
    #[test]
    fn a_record_without_a_lock_is_removed_and_not_taken_back() {
        let scratch = scratch();
        std::fs::set_permissions(scratch.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let config = config(scratch.path().join("layers"));
        drop(HomeLayerSession::open(&config, &[], &[]).unwrap());
        let planted = config.root.join("4-planted-0");
        std::fs::create_dir_all(planted.join("0/upper")).unwrap();
        // Unreadable as a record: a take-back would fail and keep the layer.
        std::fs::write(planted.join(git_take_back::RECORD_FILE), "planted").unwrap();
        let session = HomeLayerSession::open(&config, &[], &[]).unwrap();
        assert!(
            !planted.exists(),
            "a record without a lock is removed, never taken back"
        );
        drop(session);
    }

    /// The end-of-session count: files in the recorded uppers and in the
    /// private `/var/tmp`, named by their path in the sandbox; directories
    /// are not counted, and an upper that is not recorded is not read.
    #[test]
    fn discarded_files_are_counted_and_named_by_their_sandbox_path() {
        let scratch = scratch();
        std::fs::set_permissions(scratch.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let root = scratch.path().join("layers");
        let session = HomeLayerSession::open(&config(root), &[], &[]).unwrap();
        let dir = session.prepared().dir.clone();
        std::fs::create_dir_all(dir.join("0/upper/sub")).unwrap();
        std::fs::write(dir.join("0/upper/sub/f"), "x").unwrap();
        std::fs::create_dir_all(dir.join("1/upper")).unwrap();
        std::fs::write(dir.join("1/upper/unrecorded"), "x").unwrap();
        std::fs::write(dir.join(VAR_TMP_DIR).join("upper/t"), "x").unwrap();
        std::fs::create_dir(dir.join(VAR_TMP_DIR).join("upper/empty")).unwrap();
        // The overlay's mount point and work directory are not the session's.
        std::fs::write(dir.join(VAR_TMP_DIR).join("work/w"), "x").unwrap();
        // A carried file's mount point, made by the setup.
        std::fs::write(dir.join(VAR_TMP_DIR).join("upper/carried"), "").unwrap();
        let record = b"0\0/home/u/.cache\0var-tmp\0/var/tmp\0point\0/var/tmp/carried\0";
        std::fs::write(dir.join(MOUNTED_FILE), record).unwrap();
        let (count, mut named) = discarded_files(&session.dir_fd, &[]);
        named.sort();
        assert_eq!(count, 2);
        let expected = vec![
            PathBuf::from("/home/u/.cache/sub/f"),
            PathBuf::from("/var/tmp/t"),
        ];
        assert_eq!(named, expected);
    }

    /// The size check counts the contents of a directory its owner cannot
    /// read, one inside another too, and gives each its mode back.
    #[test]
    fn tree_size_counts_unreadable_directories() {
        let scratch = scratch();
        let closed = scratch.path().join("closed");
        let inner = closed.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        // Content no filesystem compresses away.
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let content: Vec<u8> = (0..1 << 20)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state.to_le_bytes()[0]
            })
            .collect();
        let mut file = File::create(inner.join("big")).unwrap();
        file.write_all(&content).unwrap();
        file.sync_all().unwrap();
        drop(file);
        // ZFS reports a file's blocks only once the transaction group that
        // holds them is written out (seconds after `fsync`): wait for them,
        // so the comparison below measures the tree and not that delay.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::fs::symlink_metadata(inner.join("big")).unwrap().blocks() * 512 < 1 << 19
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let measure = || {
            let path = scratch.path().as_os_str();
            let top = openat(libc::AT_FDCWD, path, DIRECTORY_FLAGS, 0);
            tree_size(top.unwrap())
        };
        let open_size = measure();
        assert!(
            open_size >= 1 << 19,
            "only {open_size} bytes reported; nothing to compare"
        );
        let set = |dir: &Path, mode| {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let mode = |dir: &Path| std::fs::symlink_metadata(dir).unwrap().mode() & 0o7777;
        set(&inner, 0);
        set(&closed, 0);
        let closed_size = measure();
        let closed_mode = mode(&closed);
        set(&closed, 0o700);
        let inner_mode = mode(&inner);
        set(&inner, 0o700);
        assert_eq!(
            (closed_mode, inner_mode),
            (0, 0),
            "each directory gets its mode back"
        );
        assert_eq!(closed_size, open_size);
    }
}
