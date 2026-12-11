// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a `snapshot.export` is materialised, and how it is handed to the
//! connection that asked for it, without ever following a symbolic link.
//!
//! The interpose daemon may run as root (the snapshots daemon spawns it), and
//! an export recreates the snapshot's symlinks verbatim
//! (`agentharborfs_core` `export_snapshot`). The export used to be made in the
//! shared `/tmp` and then walked *by path* — `is_dir()`, `chown(2)`,
//! `set_permissions` — which follows symlinks: an export holding a link to
//! `/etc` had root chown and chmod `/etc` recursively to the requester
//! (audit-mgr #361). Handing an export over therefore acts on the export's own
//! inodes only:
//!
//! - the tree is walked by file descriptor: each entry is examined with
//!   `fstatat(AT_SYMLINK_NOFOLLOW)`, opened with `O_NOFOLLOW`, and changed
//!   with `fchown(2)` / `fchmod(2)`; a symlink, FIFO, socket or device is
//!   given away with `fchownat(AT_SYMLINK_NOFOLLOW)` (the inode itself), so
//!   the target of a link is never touched
//!   (<https://man7.org/linux/man-pages/man2/fchownat.2.html>,
//!   <https://man7.org/linux/man-pages/man2/openat.2.html>);
//! - the walk is post-order and runs while the export is still in a staging
//!   directory only the daemon can enter, so no requester can swap an entry
//!   between the check and the change;
//! - only then is the finished export renamed (`renameat(2)`) into the
//!   requester's own 0700 directory, `<export root>/<uid>/`; the export root
//!   itself belongs to the daemon (mode 0711), never to a shared `/tmp`.

use std::ffi::{CStr, CString};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Mode of a directory of a handed-over export.
pub const EXPORT_DIR_MODE: libc::mode_t = 0o755;
/// Mode of a regular file of a handed-over export.
pub const EXPORT_FILE_MODE: libc::mode_t = 0o644;
/// Mode of the export root: the daemon's, entered (not listed) by requesters.
const EXPORT_ROOT_MODE: libc::mode_t = 0o711;
/// Mode of the staging directory and of each requester's directory.
const PRIVATE_DIR_MODE: libc::mode_t = 0o700;
/// The staging directory's name inside the export root.
const STAGING_DIR: &str = ".staging";
/// How deep an export tree may be. Each level holds one descriptor, so this
/// bounds the walk's descriptors well below the default `RLIMIT_NOFILE`.
const MAX_DEPTH: usize = 256;

fn cvt(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

fn c_string(bytes: &[u8]) -> io::Result<CString> {
    CString::new(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path contains a NUL byte"))
}

fn effective_ids() -> (u32, u32) {
    // SAFETY: geteuid and getegid have no preconditions and cannot fail.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

fn fstat(fd: BorrowedFd<'_>) -> io::Result<libc::stat> {
    // SAFETY: an all-zero `stat` is a valid out-parameter; fstat fills it.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is a live descriptor and `st` is writable.
    cvt(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) })?;
    Ok(st)
}

fn fstatat_nofollow(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<libc::stat> {
    // SAFETY: an all-zero `stat` is a valid out-parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir` is a live directory descriptor, `name` is NUL-terminated.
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

fn openat(dir: BorrowedFd<'_>, name: &CStr, flags: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: `dir` is a live directory descriptor, `name` is NUL-terminated;
    // the returned descriptor is owned by nothing else.
    let fd = cvt(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC) })?;
    // SAFETY: `fd` was just returned by openat and is owned by no one else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Open `name` in `dir` as a directory, refusing a symlink (`O_NOFOLLOW`).
fn open_dir_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<OwnedFd> {
    openat(
        dir,
        name,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
    )
}

/// Open `path` as a directory; its last component must not be a symlink.
pub fn open_dir_nofollow(path: &Path) -> io::Result<OwnedFd> {
    let c_path = c_string(path.as_os_str().as_bytes())?;
    // SAFETY: `c_path` is NUL-terminated; the descriptor is ours.
    let fd = cvt(unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    })?;
    // SAFETY: `fd` was just returned by open and is owned by no one else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn same_inode(expected: &libc::stat, actual: &libc::stat) -> io::Result<()> {
    if expected.st_dev == actual.st_dev && expected.st_ino == actual.st_ino {
        Ok(())
    } else {
        Err(io::Error::other(
            "an export entry changed while it was being handed over",
        ))
    }
}

fn clear_errno() {
    // SAFETY: the errno location is thread-local and always writable.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe {
        *libc::__errno_location() = 0
    };
    // SAFETY: as above.
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    unsafe {
        *libc::__error() = 0
    };
}

/// The names in `dir`, without `.` and `..`. The stream is closed before the
/// caller descends, so a walk holds one descriptor per level.
fn entry_names(dir: BorrowedFd<'_>) -> io::Result<Vec<CString>> {
    // `fdopendir` takes ownership of its descriptor: give it a duplicate.
    // SAFETY: F_DUPFD_CLOEXEC on a live descriptor.
    let dup = cvt(unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) })?;
    // SAFETY: `dup` is a live directory descriptor that the stream now owns.
    let stream = unsafe { libc::fdopendir(dup) };
    if stream.is_null() {
        let err = io::Error::last_os_error();
        // SAFETY: `dup` is still ours when fdopendir failed.
        unsafe { libc::close(dup) };
        return Err(err);
    }
    // The duplicate shares the file offset with `dir`; start from the top.
    // SAFETY: `stream` is a live directory stream.
    unsafe { libc::rewinddir(stream) };
    let mut names = Vec::new();
    let result = loop {
        clear_errno();
        // SAFETY: `stream` is a live directory stream.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            let err = io::Error::last_os_error();
            break match err.raw_os_error() {
                Some(0) | None => Ok(()),
                Some(_) => Err(err),
            };
        }
        // SAFETY: readdir returned a valid entry whose name is NUL-terminated.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if !matches!(name.to_bytes(), b"." | b"..") {
            names.push(name.to_owned());
        }
    };
    // SAFETY: `stream` is live and closed exactly once.
    unsafe { libc::closedir(stream) };
    result.map(|()| names)
}

fn give_inode(fd: BorrowedFd<'_>, uid: u32, gid: u32, mode: libc::mode_t) -> io::Result<()> {
    // SAFETY: `fd` is a live descriptor of the inode being handed over.
    cvt(unsafe { libc::fchown(fd.as_raw_fd(), uid, gid) })?;
    // SAFETY: as above.
    cvt(unsafe { libc::fchmod(fd.as_raw_fd(), mode) })?;
    Ok(())
}

/// Give the tree under `dir`, and `dir` itself, to `uid:gid` — directories
/// [`EXPORT_DIR_MODE`], regular files [`EXPORT_FILE_MODE`] — post-order and
/// without following any symbolic link: a link is given away as the link
/// itself, and its target, inside the tree or outside it, keeps its owner and
/// mode.
pub fn give_tree_nofollow(dir: BorrowedFd<'_>, uid: u32, gid: u32) -> io::Result<()> {
    give_children(dir, uid, gid, 0)?;
    give_inode(dir, uid, gid, EXPORT_DIR_MODE)
}

fn give_children(dir: BorrowedFd<'_>, uid: u32, gid: u32, depth: usize) -> io::Result<()> {
    if depth >= MAX_DEPTH {
        return Err(io::Error::other(format!(
            "the export is deeper than {MAX_DEPTH} directories"
        )));
    }
    for name in entry_names(dir)? {
        let st = fstatat_nofollow(dir, &name)?;
        match st.st_mode & libc::S_IFMT {
            libc::S_IFDIR => {
                let child = open_dir_at(dir, &name)?;
                same_inode(&st, &fstat(child.as_fd())?)?;
                give_children(child.as_fd(), uid, gid, depth + 1)?;
                give_inode(child.as_fd(), uid, gid, EXPORT_DIR_MODE)?;
            }
            libc::S_IFREG => {
                let file = openat(
                    dir,
                    &name,
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY,
                )?;
                same_inode(&st, &fstat(file.as_fd())?)?;
                give_inode(file.as_fd(), uid, gid, EXPORT_FILE_MODE)?;
            }
            // A symlink, FIFO, socket or device: its own ownership only,
            // never anything reached through it.
            _ => {
                // SAFETY: `dir` is live and `name` is NUL-terminated.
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
    }
    Ok(())
}

/// Make (or reuse) the directory `name` in `parent`, owned by `uid:gid` with
/// `mode`. An existing entry must be a real directory (not a symlink) owned
/// by `uid` or by the daemon; anything else is refused.
fn ensure_child_dir(
    parent: BorrowedFd<'_>,
    name: &CStr,
    uid: u32,
    gid: u32,
    mode: libc::mode_t,
) -> io::Result<OwnedFd> {
    // SAFETY: `parent` is live and `name` is NUL-terminated.
    if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), PRIVATE_DIR_MODE) } != 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EEXIST) {
            return Err(err);
        }
    }
    let dir = open_dir_at(parent, name)?;
    let st = fstat(dir.as_fd())?;
    let (euid, _) = effective_ids();
    if st.st_uid != uid && st.st_uid != euid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "export directory {} belongs to uid {}, not to uid {uid}",
                name.to_string_lossy(),
                st.st_uid
            ),
        ));
    }
    give_inode(dir.as_fd(), uid, gid, mode)?;
    Ok(dir)
}

/// The directories an export goes through: the daemon-only staging directory
/// it is materialised and handed over in, and the requester's own 0700
/// directory it is then renamed into.
pub struct ExportDirs {
    pub staging: OwnedFd,
    pub staging_path: PathBuf,
    pub user: OwnedFd,
    pub user_path: PathBuf,
}

/// Prepare `export_root` (the daemon's, mode 0711), its staging directory
/// and the directory of requester `uid:gid` (mode 0700).
///
/// The export root is made if missing; an existing one must be a real
/// directory of the daemon's own user (it may sit under a shared temporary
/// directory, where another user could have made it first).
pub fn prepare_export_dirs(export_root: &Path, uid: u32, gid: u32) -> io::Result<ExportDirs> {
    let (euid, egid) = effective_ids();
    if euid != 0 && euid != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("a daemon running as uid {euid} cannot hand an export to uid {uid}"),
        ));
    }
    match std::fs::create_dir(export_root) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    let root = open_dir_nofollow(export_root)?;
    let st = fstat(root.as_fd())?;
    if st.st_uid != euid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "the export root {} belongs to uid {}, not to this daemon (uid {euid})",
                export_root.display(),
                st.st_uid
            ),
        ));
    }
    // SAFETY: `root` is a live descriptor of a directory this user owns.
    cvt(unsafe { libc::fchmod(root.as_raw_fd(), EXPORT_ROOT_MODE) })?;

    let staging_name = c_string(STAGING_DIR.as_bytes())?;
    let staging = ensure_child_dir(root.as_fd(), &staging_name, euid, egid, PRIVATE_DIR_MODE)?;
    let user_name = c_string(uid.to_string().as_bytes())?;
    let user = ensure_child_dir(root.as_fd(), &user_name, uid, gid, PRIVATE_DIR_MODE)?;
    Ok(ExportDirs {
        staging,
        staging_path: export_root.join(STAGING_DIR),
        user,
        user_path: export_root.join(uid.to_string()),
    })
}

/// Move the finished export `name` from the staging directory into the
/// requester's directory, by descriptor (`renameat(2)`).
pub fn publish_export(dirs: &ExportDirs, name: &std::ffi::OsStr) -> io::Result<PathBuf> {
    let c_name = c_string(name.as_bytes())?;
    // SAFETY: both descriptors are live directories; the names are
    // NUL-terminated.
    cvt(unsafe {
        libc::renameat(
            dirs.staging.as_raw_fd(),
            c_name.as_ptr(),
            dirs.user.as_raw_fd(),
            c_name.as_ptr(),
        )
    })?;
    Ok(dirs.user_path.join(name))
}

/// The export root a daemon uses when its binary names none: per daemon
/// user, under the system temporary directory, and checked by
/// [`prepare_export_dirs`] before use.
pub fn default_export_root() -> PathBuf {
    let (euid, _) = effective_ids();
    std::env::temp_dir().join(format!(".agentharborfs-exports-{euid}"))
}

/// The export root of the daemon whose socket is `socket`: beside it, in the
/// session's runtime directory.
pub fn export_root_for(socket: &Path) -> PathBuf {
    let name = socket
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "agentharborfs".to_string());
    socket
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(".{name}.exports"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    /// A stand-in for a root-owned system tree (`/etc`): a directory and a
    /// file whose owner and mode the walk must leave alone.
    struct Victim {
        dir: PathBuf,
        file: PathBuf,
        dir_meta: (u32, u32, u32),
        file_meta: (u32, u32, u32),
    }

    fn meta_of(path: &Path) -> (u32, u32, u32) {
        let meta = std::fs::metadata(path).expect("stat victim");
        (meta.uid(), meta.gid(), meta.mode() & 0o7777)
    }

    fn victim(root: &Path) -> Victim {
        let dir = root.join("etc");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750)).unwrap();
        let file = dir.join("shadow");
        std::fs::write(&file, b"root:*:\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        Victim {
            dir_meta: meta_of(&dir),
            file_meta: meta_of(&file),
            dir,
            file,
        }
    }

    /// The uid:gid the walk hands the export to: another identity when the
    /// test runs as root (so a followed link would be visible), else the
    /// test's own (the walk then still must not touch the targets' modes).
    fn requester() -> (u32, u32) {
        let (euid, egid) = effective_ids();
        if euid == 0 {
            (4343, 4343)
        } else {
            (euid, egid)
        }
    }

    #[test]
    fn export_walk_never_follows_symlinks_to_a_dir_or_a_file() {
        let temp = tempfile::tempdir().unwrap();
        let victim = victim(temp.path());
        let export = temp.path().join("export");
        std::fs::create_dir_all(export.join("sub")).unwrap();
        std::fs::write(export.join("sub/regular"), b"data").unwrap();
        symlink(&victim.dir, export.join("etc-link")).unwrap();
        symlink(&victim.file, export.join("sub/shadow-link")).unwrap();

        let (uid, gid) = requester();
        let root = open_dir_nofollow(&export).unwrap();
        give_tree_nofollow(root.as_fd(), uid, gid).expect("hand the export over");

        assert_eq!(
            meta_of(&victim.dir),
            victim.dir_meta,
            "the linked directory was changed"
        );
        assert_eq!(
            meta_of(&victim.file),
            victim.file_meta,
            "the linked file was changed"
        );
        // The export's own entries were handed over.
        let regular = std::fs::symlink_metadata(export.join("sub/regular")).unwrap();
        assert_eq!((regular.uid(), regular.mode() & 0o777), (uid, 0o644));
        let sub = std::fs::symlink_metadata(export.join("sub")).unwrap();
        assert_eq!((sub.uid(), sub.mode() & 0o777), (uid, 0o755));
        let link = std::fs::symlink_metadata(export.join("etc-link")).unwrap();
        assert!(link.file_type().is_symlink());
        assert_eq!(link.uid(), uid, "the link itself belongs to the requester");
    }

    #[test]
    fn export_dirs_are_private_per_user_and_refuse_a_symlinked_root() {
        let temp = tempfile::tempdir().unwrap();
        let (uid, gid) = requester();
        let root = temp.path().join("exports");
        let dirs = prepare_export_dirs(&root, uid, gid).expect("prepare export dirs");
        let user = std::fs::symlink_metadata(&dirs.user_path).unwrap();
        assert_eq!((user.uid(), user.mode() & 0o777), (uid, 0o700));
        let staging = std::fs::symlink_metadata(&dirs.staging_path).unwrap();
        assert_eq!(staging.mode() & 0o777, 0o700);
        assert_eq!(staging.uid(), effective_ids().0);

        // A symlink planted where the export root goes is never used.
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let planted = temp.path().join("planted");
        symlink(&elsewhere, &planted).unwrap();
        assert!(prepare_export_dirs(&planted, uid, gid).is_err());
        assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
    }
}
