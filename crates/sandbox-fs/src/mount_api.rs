// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Thin, checked wrappers over the Linux mount API used to carry out a
//! [`crate::policy::WritePlan`] inside the sandbox's mount namespace.
//!
//! Every function here must run in the sandbox child, after it has entered
//! its own user and mount namespaces and made `/` private. Calling them in the
//! host namespace would change the host's mounts (or fail with `EPERM`).
//!
//! References:
//! - `mount_setattr(2)`: <https://man7.org/linux/man-pages/man2/mount_setattr.2.html>
//! - `open_tree(2)` / `move_mount(2)`:
//!   <https://github.com/torvalds/linux/blob/master/fs/namespace.c> (no man page
//!   in older distributions; semantics per the kernel source and
//!   <https://lwn.net/Articles/759499/>)
//! - Mount locking across user namespaces: `mount_namespaces(7)`,
//!   "Restrictions on mount namespaces".
//! - `openat2(2)` and its `RESOLVE_*` flags:
//!   <https://man7.org/linux/man-pages/man2/openat2.2.html>

use nix::mount::{MsFlags, mount};
use std::ffi::CString;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::Result;
use crate::error::Error;

// Constants from <linux/mount.h> / <linux/fcntl.h>. Defined locally because
// not every libc release exports them for every target.
const AT_RECURSIVE: libc::c_uint = 0x8000;
const OPEN_TREE_CLONE: libc::c_uint = 0x1;
const OPEN_TREE_CLOEXEC: libc::c_uint = libc::O_CLOEXEC as libc::c_uint;
const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 0x0000_0004;
const MOVE_MOUNT_T_EMPTY_PATH: libc::c_uint = 0x0000_0040;
const MOUNT_ATTR_RDONLY: u64 = 0x0000_0001;
/// `RESOLVE_NO_SYMLINKS` from <linux/openat2.h>: fail with `ELOOP` on any
/// symbolic link (magic links included) in any component of the path.
const RESOLVE_NO_SYMLINKS: u64 = 0x04;

/// `struct open_how` from <linux/openat2.h> (`OPEN_HOW_SIZE_VER0` = 24).
#[repr(C)]
#[derive(Default)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

/// `struct mount_attr` from <linux/mount.h> (`MOUNT_ATTR_SIZE_VER0` = 32).
#[repr(C)]
#[derive(Default)]
struct MountAttr {
    attr_set: u64,
    attr_clr: u64,
    propagation: u64,
    userns_fd: u64,
}

fn c_path(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| Error::Mount(format!("path contains a NUL byte: {}", path.display())))
}

fn last_error(what: &str, path: &Path) -> Error {
    Error::Mount(format!(
        "{what} {}: {}",
        path.display(),
        std::io::Error::last_os_error()
    ))
}

/// `mount_setattr(2)` setting (`readonly = true`) or clearing the read-only
/// flag of the mount at `path`, and of every mount below it when `flags`
/// holds `AT_RECURSIVE`. Returns the OS error as the kernel reported it.
fn mount_setattr_readonly(path: &Path, readonly: bool, flags: libc::c_uint) -> std::io::Result<()> {
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
    let attr = MountAttr {
        attr_set: if readonly { MOUNT_ATTR_RDONLY } else { 0 },
        attr_clr: if readonly { 0 } else { MOUNT_ATTR_RDONLY },
        ..MountAttr::default()
    };
    // SAFETY: `cpath` is a valid NUL-terminated string and `attr` a valid
    // `mount_attr` of the size passed; the kernel only reads from both.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            libc::AT_FDCWD,
            cpath.as_ptr(),
            flags,
            &attr as *const MountAttr,
            std::mem::size_of::<MountAttr>(),
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Set (`readonly = true`) or clear the read-only flag on the mount at `path`
/// and every mount below it, in one `mount_setattr(AT_RECURSIVE)` call.
///
/// Only mount flags are touched: other (possibly locked) flags such as
/// `nosuid`/`nodev` are preserved, which a classic `MS_REMOUNT` in a user
/// namespace would have to reproduce exactly or fail with `EPERM`.
pub fn set_readonly_recursive(path: &Path, readonly: bool) -> Result<()> {
    mount_setattr_readonly(path, readonly, AT_RECURSIVE).map_err(|e| {
        let what = if readonly {
            "mount_setattr(RDONLY) on"
        } else {
            "mount_setattr(clear RDONLY) on"
        };
        Error::Mount(format!("{what} {}: {e}", path.display()))
    })
}

/// Make the mount at `path` and the mounts below it writable again, for a
/// sandbox's writable area (`specs/Sandboxing/Local-Sandboxing-on-Linux.md`
/// §5.4.1 "Sealing", §31.2 "Locked mounts inside a writable area").
///
/// One recursive `mount_setattr` normally does it. It fails as a whole, and
/// changes nothing, with `EPERM` when a mount below `path` arrived read-only
/// and locked from an enclosing mount namespace (`MNT_LOCK_READONLY`, set
/// when a mount namespace is copied into a less privileged user namespace;
/// see mount_namespaces(7), "Restrictions on mount namespaces"). That is
/// what a nested sandbox meets when the launcher one level up hid its own
/// state directories inside the workspace it hands on. Such a mount can
/// never be made writable here and is not the area's content, so in that
/// case each mount listed at or below `path` is re-opened on its own, and
/// one the kernel refuses with `EPERM` stays read-only: the failure is in
/// the safe direction.
///
/// Each listed mount is reached by descriptor, never by a path the kernel
/// resolves again ([`open_listed_mount`]): no symbolic link is followed in
/// any component, so a process sharing the area cannot redirect the change
/// by swapping a directory for a link, and the descriptor must be on the
/// very mount the listing names. A mount that is not reachable that way (a
/// link where its mount point was, a mount covered by a later one, a mount
/// point that is gone) is skipped: nothing is changed through it. The
/// area's own mount must be reachable and must become writable, or this
/// fails. Returns the mount points left read-only.
///
/// `area` is the descriptor of the area's own mount, as [`bind_opened`]
/// returns it.
pub fn reopen_writable(area: BorrowedFd<'_>) -> Result<Vec<PathBuf>> {
    let fail = |e: std::io::Error, at: &Path| {
        Error::Mount(format!(
            "mount_setattr(clear RDONLY) on {}: {e}",
            at.display()
        ))
    };
    match mount_setattr_readonly_fd(area, false, AT_RECURSIVE) {
        Ok(()) => return Ok(Vec::new()),
        Err(e) if e.raw_os_error() == Some(libc::EPERM) => {}
        Err(e) => return Err(fail(e, &descriptor(area))),
    }
    // Where the area lies now, as the kernel names it: no link is in it.
    let path = place_of(area)?;
    let path = path.as_path();
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|e| Error::Mount(format!("read /proc/self/mountinfo: {e}")))?;
    let mut kept_read_only = Vec::new();
    let mut area_reopened = false;
    for (mount_id, mount_point) in mounts_at_or_below(&mountinfo, path) {
        let is_area = mount_point == path;
        let fd =
            match open_listed_mount(&mount_point, mount_id).map_err(|e| fail(e, &mount_point))? {
                ListedMount::Reachable(fd) => fd,
                // The area's own path lists every mount stacked on it; only the
                // topmost is reachable, and the others are skipped like any
                // covered mount.
                ListedMount::Unreachable(why) => {
                    tracing::debug!(
                        mount_point = %mount_point.display(),
                        mount_id,
                        why,
                        "listed mount not reachable by descriptor; left unchanged"
                    );
                    continue;
                }
            };
        match mount_setattr_readonly_fd(fd.as_fd(), false, 0) {
            Ok(()) => area_reopened |= is_area,
            Err(e) if !is_area && e.raw_os_error() == Some(libc::EPERM) => {
                kept_read_only.push(mount_point);
            }
            Err(e) if !is_area && e.raw_os_error() == Some(libc::EINVAL) => {}
            Err(e) => return Err(fail(e, &mount_point)),
        }
    }
    if !area_reopened {
        return Err(Error::Mount(format!(
            "re-open {} writable: none of the mounts listed at it is reachable without \
             following a symbolic link",
            path.display()
        )));
    }
    Ok(kept_read_only)
}

/// A mount listed in mountinfo, as this process can reach it.
pub(crate) enum ListedMount {
    /// An `O_PATH` descriptor on the listed mount's root.
    Reachable(OwnedFd),
    /// Not reachable without trusting a path: why.
    Unreachable(&'static str),
}

/// `statx` mask bit for `stx_mnt_id` (<linux/stat.h>, Linux 5.8).
const STATX_MNT_ID: libc::c_uint = 0x0000_1000;

/// The kernel's `struct statx`, as `include/uapi/linux/stat.h` lays it out
/// (<https://man7.org/linux/man-pages/man2/statx.2.html>).
///
/// Declared here rather than taken from `libc` because the `libc` crate
/// defines `statx` and `struct statx` for musl only under its `musl_v1_2_3`
/// cfg, which the static musl release build (`ah-musl-static`) does not set:
/// with `libc::statx` that build failed to compile (release dry run
/// 47895189469). The layout is the kernel's ABI, the same under every C
/// library, and the call goes through `syscall(SYS_statx, ...)`, which both
/// glibc and musl provide.
#[repr(C)]
struct KernelStatx {
    stx_mask: u32,
    stx_blksize: u32,
    stx_attributes: u64,
    stx_nlink: u32,
    stx_uid: u32,
    stx_gid: u32,
    stx_mode: u16,
    spare0: u16,
    stx_ino: u64,
    stx_size: u64,
    stx_blocks: u64,
    stx_attributes_mask: u64,
    /// `stx_atime`, `stx_btime`, `stx_ctime`, `stx_mtime`: each a
    /// `struct statx_timestamp` of 16 bytes.
    timestamps: [[u64; 2]; 4],
    stx_rdev_major: u32,
    stx_rdev_minor: u32,
    stx_dev_major: u32,
    stx_dev_minor: u32,
    stx_mnt_id: u64,
    /// The rest of the 256 bytes the kernel reserves (`stx_dio_mem_align`
    /// onwards); never read here.
    spare: [u64; 13],
}

// The kernel ABI: 256 bytes, with `stx_mnt_id` at offset 0x90.
const _: () = assert!(std::mem::size_of::<KernelStatx>() == 0x100);
const _: () = assert!(std::mem::offset_of!(KernelStatx, stx_mnt_id) == 0x90);

/// The id of the mount `fd` is on, from `statx(fd, "", AT_EMPTY_PATH,
/// STATX_MNT_ID)`. An error when the call fails, and `Unsupported` when the
/// kernel does not report the mount id (it needs Linux 5.8 or later).
fn statx_mount_id(fd: BorrowedFd<'_>) -> std::io::Result<u64> {
    // SAFETY: an all-zero `KernelStatx` is a valid value (plain integers).
    let mut stx: KernelStatx = unsafe { std::mem::zeroed() };
    // SAFETY: `stx` is valid, writable storage of the size statx(2) fills;
    // the empty path with AT_EMPTY_PATH makes it describe `fd` itself.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_statx,
            fd.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            STATX_MNT_ID,
            &mut stx as *mut KernelStatx,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if stx.stx_mask & STATX_MNT_ID == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "statx did not report a mount id (Linux 5.8 or later is required)",
        ));
    }
    Ok(stx.stx_mnt_id)
}

/// Open the mount `mount_id` at `mount_point` without following any
/// symbolic link (`openat2` with `RESOLVE_NO_SYMLINKS`),
/// and confirm by `statx(STATX_MNT_ID)` that the descriptor is on that very
/// mount. Anything else is [`ListedMount::Unreachable`]: a link in any
/// component (`ELOOP`), a vanished path, or another mount at the path (the
/// listed one covered by a later mount, or swapped away).
pub(crate) fn open_listed_mount(mount_point: &Path, mount_id: u64) -> std::io::Result<ListedMount> {
    let cpath = CString::new(mount_point.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
    let how = OpenHow {
        // No O_NOFOLLOW: with O_PATH it would return a descriptor on a
        // trailing symbolic link itself (openat2(2), RESOLVE_NO_SYMLINKS),
        // which sits on the listed mount and would pass the id check.
        // RESOLVE_NO_SYMLINKS alone refuses a link in every component,
        // the last included, with ELOOP.
        flags: (libc::O_PATH | libc::O_CLOEXEC) as u64,
        resolve: RESOLVE_NO_SYMLINKS,
        ..OpenHow::default()
    };
    // SAFETY: valid NUL-terminated path and a valid `open_how` of the size
    // passed; returns a new descriptor or -1.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            libc::AT_FDCWD,
            cpath.as_ptr(),
            &how as *const OpenHow,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ELOOP) => Ok(ListedMount::Unreachable("a symbolic link is in its path")),
            Some(libc::ENOENT | libc::ENOTDIR) => {
                Ok(ListedMount::Unreachable("its mount point is gone"))
            }
            _ => Err(error),
        };
    }
    // SAFETY: the kernel returned a fresh file descriptor we now own.
    let fd = unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) };
    if statx_mount_id(fd.as_fd())? != mount_id {
        return Ok(ListedMount::Unreachable(
            "another mount is at its path (covered or replaced)",
        ));
    }
    Ok(ListedMount::Reachable(fd))
}

/// `mount_setattr(fd, "", AT_EMPTY_PATH)` setting or clearing the read-only
/// flag of the mount `fd` is on, and of every mount below it when `flags`
/// holds `AT_RECURSIVE`.
fn mount_setattr_readonly_fd(
    fd: BorrowedFd<'_>,
    readonly: bool,
    flags: libc::c_uint,
) -> std::io::Result<()> {
    let attr = MountAttr {
        attr_set: if readonly { MOUNT_ATTR_RDONLY } else { 0 },
        attr_clr: if readonly { 0 } else { MOUNT_ATTR_RDONLY },
        ..MountAttr::default()
    };
    // SAFETY: an empty NUL-terminated path with AT_EMPTY_PATH names `fd`
    // itself; `attr` is a valid `mount_attr` of the size passed.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            fd.as_raw_fd(),
            c"".as_ptr(),
            flags | libc::AT_EMPTY_PATH as libc::c_uint,
            &attr as *const MountAttr,
            std::mem::size_of::<MountAttr>(),
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The mounts at or below `path` in `mountinfo` (the contents of
/// `/proc/self/mountinfo`) as `(mount id, unescaped mount point)`, in
/// mount order within each mount point and outermost mount point first.
pub(crate) fn mounts_at_or_below(mountinfo: &str, path: &Path) -> Vec<(u64, PathBuf)> {
    use std::os::unix::ffi::OsStringExt as _;
    let mut mounts: Vec<(u64, PathBuf)> = Vec::new();
    for line in mountinfo.lines() {
        let mut fields = line.split(' ');
        let (Some(id), Some(raw)) = (fields.next(), fields.nth(3)) else {
            continue;
        };
        let Ok(id) = id.parse::<u64>() else {
            continue;
        };
        let point = PathBuf::from(std::ffi::OsString::from_vec(unescape_mountinfo(raw)));
        if point.starts_with(path) {
            mounts.push((id, point));
        }
    }
    // Stable: mounts stacked at one point keep their mount order.
    mounts.sort_by_key(|(_, point)| point.components().count());
    mounts
}

/// The snapshot directories of the mounts in `mountinfo` (the contents of
/// `/proc/self/mountinfo`): `<mount point>/.zfs` of every ZFS dataset, and
/// `<mount point>/.snapshot` of every NFS and SMB mount (the snapshot
/// directory NetApp-style servers present). Each lets any reader of the
/// mount reach every snapshot of it by path, including copies of files the
/// sandbox hides at their live path, whether or not the directory is listed
/// (ZFS's `snapdir=hidden` only leaves it out of listings). Derived from the
/// mount table alone: nothing is listed or opened here, since a look into a
/// snapshot directory mounts the snapshot.
pub fn snapshot_dirs_of_mounts(mountinfo: &str) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;
    let mut out: Vec<PathBuf> = Vec::new();
    for line in mountinfo.lines() {
        let Some((head, tail)) = line.split_once(" - ") else {
            continue;
        };
        let Some(raw) = head.split(' ').nth(4) else {
            continue;
        };
        let Some(fstype) = tail.split(' ').next() else {
            continue;
        };
        let name = match fstype {
            "zfs" => ".zfs",
            "nfs" | "nfs4" | "cifs" | "smb3" => ".snapshot",
            _ => continue,
        };
        let point = PathBuf::from(std::ffi::OsString::from_vec(unescape_mountinfo(raw)));
        let dir = point.join(name);
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}

/// Every mount in `mountinfo` (the contents of `/proc/self/mountinfo`) as
/// `(unescaped mount point, filesystem type)`, in the table's order, which
/// is mount order: of the mounts stacked at one point, the topmost is last.
pub fn mount_table(mountinfo: &str) -> Vec<(PathBuf, String)> {
    use std::os::unix::ffi::OsStringExt as _;
    let mut out = Vec::new();
    for line in mountinfo.lines() {
        let Some((head, tail)) = line.split_once(" - ") else {
            continue;
        };
        let (Some(raw), Some(fstype)) = (head.split(' ').nth(4), tail.split(' ').next()) else {
            continue;
        };
        let point = PathBuf::from(std::ffi::OsString::from_vec(unescape_mountinfo(raw)));
        out.push((point, fstype.to_string()));
    }
    out
}

/// The filesystem type of the mount `path` lies on, given [`mount_table`]:
/// the topmost mount at the longest mount point that contains `path`.
pub fn filesystem_type_of(table: &[(PathBuf, String)], path: &Path) -> Option<String> {
    table
        .iter()
        .enumerate()
        .filter(|(_, (point, _))| path.starts_with(point))
        .max_by_key(|(index, (point, _))| (point.components().count(), *index))
        .map(|(_, (_, fstype))| fstype.clone())
}

/// Undo the octal escapes (`\ooo`) the kernel writes in mountinfo for a
/// space, tab, newline or backslash (`show_mountinfo`, `mangle`).
fn unescape_mountinfo(raw: &str) -> Vec<u8> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        // `\ooo` with a first digit of at most 3, so the value fits a byte.
        let escape = bytes.get(i + 1..i + 4).filter(|digits| {
            bytes[i] == b'\\'
                && (b'0'..=b'3').contains(&digits[0])
                && digits.iter().all(|digit| (b'0'..=b'7').contains(digit))
        });
        match escape {
            Some(digits) => {
                out.push(digits.iter().fold(0u8, |value, digit| value * 8 + (digit - b'0')));
                i += 4;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    out
}

/// Detach a recursive clone of the mount tree at `path`. The returned fd keeps
/// the clone alive; attach it elsewhere with [`attach_tree`]. Used to carry the
/// sandbox's own mounts across a tmpfs that is about to cover their parent.
pub fn clone_tree(path: &Path) -> Result<OwnedFd> {
    let cpath = c_path(path)?;
    // SAFETY: valid NUL-terminated path; returns a new fd or -1.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_open_tree,
            libc::AT_FDCWD,
            cpath.as_ptr(),
            OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC | AT_RECURSIVE,
        )
    };
    if fd < 0 {
        return Err(last_error("open_tree(CLONE|RECURSIVE)", path));
    }
    // SAFETY: the kernel returned a fresh file descriptor we now own.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) })
}

/// Attach a tree detached by [`clone_tree`] at `target` (which must exist).
pub fn attach_tree(tree: &OwnedFd, target: &Path) -> Result<()> {
    let ctarget = c_path(target)?;
    let empty = c"";
    // SAFETY: valid fd and NUL-terminated strings.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            tree.as_raw_fd(),
            empty.as_ptr(),
            libc::AT_FDCWD,
            ctarget.as_ptr(),
            MOVE_MOUNT_F_EMPTY_PATH,
        )
    };
    if rc != 0 {
        return Err(last_error("move_mount onto", target));
    }
    Ok(())
}

/// Open the directory at the absolute `path` as an `O_PATH` descriptor,
/// refusing (with `ELOOP`) if any component of the path, the last one
/// included, is a symbolic link. The descriptor names the directory itself,
/// not its path: it keeps naming it after a rename, and keeps its inode alive
/// (so its device and inode numbers cannot be reused) while it is open.
///
/// Used to pin a sandbox's writable directories when they are validated and
/// to find them again, in the sandbox's own mount namespace, by a walk that a
/// directory swapped for a symlink cannot redirect.
pub fn open_directory_no_symlinks(path: &Path) -> Result<OwnedFd> {
    if !path.is_absolute() {
        return Err(Error::Mount(format!(
            "{} must be an absolute path",
            path.display()
        )));
    }
    let cpath = c_path(path)?;
    let how = OpenHow {
        flags: (libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64,
        resolve: RESOLVE_NO_SYMLINKS,
        ..OpenHow::default()
    };
    // SAFETY: valid NUL-terminated path and a valid `open_how` of the size
    // passed; returns a new descriptor or -1.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            libc::AT_FDCWD,
            cpath.as_ptr(),
            &how as *const OpenHow,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        return Err(last_error(
            "openat2(O_PATH|O_DIRECTORY, RESOLVE_NO_SYMLINKS)",
            path,
        ));
    }
    // SAFETY: the kernel returned a fresh file descriptor we now own.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) })
}

/// The device and inode numbers of the file `fd` refers to, which identify a
/// directory independently of the path it is reached by.
pub fn file_identity(fd: BorrowedFd<'_>) -> Result<(u64, u64)> {
    let stat = nix::sys::stat::fstat(fd.as_raw_fd())
        .map_err(|e| Error::Mount(format!("fstat descriptor {}: {e}", fd.as_raw_fd())))?;
    #[allow(clippy::useless_conversion)] // `dev_t`/`ino_t` widths vary by target.
    Ok((u64::from(stat.st_dev), u64::from(stat.st_ino)))
}

/// Recursively bind-mount the directory `dir` (a descriptor opened in the
/// current mount namespace) onto itself, like [`bind_onto_itself`] but
/// without resolving any path: the source and the mountpoint are both the
/// very directory `dir` names. With `writable` set, the new mount tree's
/// read-only flag is set (`Some(false)`) or cleared (`Some(true)`) before it
/// is attached, so nothing else is ever made writable by it.
///
/// `open_tree(OPEN_TREE_CLONE)` only clones mounts of the caller's own mount
/// namespace (`EINVAL` otherwise), so `dir` cannot be a descriptor opened in
/// another namespace; find the directory again in this one with
/// [`open_directory_no_symlinks`] and compare [`file_identity`].
pub fn bind_directory_onto_itself(dir: BorrowedFd<'_>, writable: Option<bool>) -> Result<()> {
    let what = || PathBuf::from(format!("descriptor {}", dir.as_raw_fd()));
    // SAFETY: valid fd and an empty NUL-terminated path (AT_EMPTY_PATH);
    // returns a new fd or -1.
    let tree = unsafe {
        libc::syscall(
            libc::SYS_open_tree,
            dir.as_raw_fd(),
            c"".as_ptr(),
            OPEN_TREE_CLONE
                | OPEN_TREE_CLOEXEC
                | AT_RECURSIVE
                | libc::AT_EMPTY_PATH as libc::c_uint,
        )
    };
    if tree < 0 {
        return Err(last_error("open_tree(CLONE|RECURSIVE|EMPTY_PATH)", &what()));
    }
    // SAFETY: the kernel returned a fresh file descriptor we now own.
    let tree = unsafe { OwnedFd::from_raw_fd(tree as libc::c_int) };
    if let Some(writable) = writable {
        let attr = MountAttr {
            attr_set: if writable { 0 } else { MOUNT_ATTR_RDONLY },
            attr_clr: if writable { MOUNT_ATTR_RDONLY } else { 0 },
            ..MountAttr::default()
        };
        // SAFETY: valid fd, empty path, and a valid `mount_attr` of the
        // size passed; the kernel only reads from them.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_mount_setattr,
                tree.as_raw_fd(),
                c"".as_ptr(),
                AT_RECURSIVE | libc::AT_EMPTY_PATH as libc::c_uint,
                &attr as *const MountAttr,
                std::mem::size_of::<MountAttr>(),
            )
        };
        if rc != 0 {
            return Err(last_error(
                "mount_setattr on the detached clone of",
                &what(),
            ));
        }
    }
    // SAFETY: valid fds and empty NUL-terminated paths.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            tree.as_raw_fd(),
            c"".as_ptr(),
            dir.as_raw_fd(),
            c"".as_ptr(),
            MOVE_MOUNT_F_EMPTY_PATH | MOVE_MOUNT_T_EMPTY_PATH,
        )
    };
    if rc != 0 {
        return Err(last_error("move_mount onto", &what()));
    }
    Ok(())
}

/// A path that leads to what `fd` refers to, whatever has happened to the path
/// it was opened by.
fn opened_path(fd: BorrowedFd<'_>) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}

/// Where what `fd` refers to lies now, as the kernel names it: no link is in
/// that path.
pub fn place_of(fd: BorrowedFd<'_>) -> Result<PathBuf> {
    Ok(std::fs::read_link(opened_path(fd))?)
}

/// How a descriptor is named in an error.
fn descriptor(fd: BorrowedFd<'_>) -> PathBuf {
    PathBuf::from(format!("descriptor {}", fd.as_raw_fd()))
}

/// [`clone_tree`] of what `source` refers to, without resolving a path.
pub fn clone_opened(source: BorrowedFd<'_>) -> Result<OwnedFd> {
    // SAFETY: valid fd and an empty NUL-terminated path (AT_EMPTY_PATH);
    // returns a new fd or -1.
    let tree = unsafe {
        libc::syscall(
            libc::SYS_open_tree,
            source.as_raw_fd(),
            c"".as_ptr(),
            OPEN_TREE_CLONE
                | OPEN_TREE_CLOEXEC
                | AT_RECURSIVE
                | libc::AT_EMPTY_PATH as libc::c_uint,
        )
    };
    if tree < 0 {
        return Err(last_error(
            "open_tree(CLONE|RECURSIVE|EMPTY_PATH)",
            &descriptor(source),
        ));
    }
    // SAFETY: the kernel returned a fresh file descriptor we now own.
    Ok(unsafe { OwnedFd::from_raw_fd(tree as libc::c_int) })
}

/// Recursively bind-mount what `source` refers to onto what `target` refers
/// to, two descriptors opened in the current mount namespace, without
/// resolving a path. Both are directories, or neither is. Returns the new
/// mount.
pub fn bind_opened(source: BorrowedFd<'_>, target: BorrowedFd<'_>) -> Result<OwnedFd> {
    let tree = clone_opened(source)?;
    // SAFETY: valid fds and empty NUL-terminated paths.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            tree.as_raw_fd(),
            c"".as_ptr(),
            target.as_raw_fd(),
            c"".as_ptr(),
            MOVE_MOUNT_F_EMPTY_PATH | MOVE_MOUNT_T_EMPTY_PATH,
        )
    };
    if rc != 0 {
        return Err(last_error("move_mount onto", &descriptor(target)));
    }
    Ok(tree)
}

/// Attach a read-only recursive clone of the mount tree at `source` onto
/// `target`, like `bwrap --ro-bind`. The read-only flag is set on the
/// detached clone before it is attached, so the new mount is never writable,
/// not even briefly.
///
/// `target` is resolved like any mount target (symbolic links are followed);
/// a caller that must not bind over a link's destination checks that
/// `target` is canonical first.
pub fn bind_readonly(source: &Path, target: &Path) -> Result<()> {
    attach_readonly(&clone_tree(source)?, source, target)
}

/// [`bind_readonly`] of what `source` refers to, opened from `named`, without
/// resolving that path again.
pub fn bind_opened_readonly(source: BorrowedFd<'_>, named: &Path, target: &Path) -> Result<()> {
    attach_readonly(&clone_opened(source)?, named, target)
}

fn attach_readonly(tree: &OwnedFd, source: &Path, target: &Path) -> Result<()> {
    let attr = MountAttr {
        attr_set: MOUNT_ATTR_RDONLY,
        ..MountAttr::default()
    };
    // SAFETY: valid fd, empty path, and a valid `mount_attr` of the size
    // passed; the kernel only reads from them.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            tree.as_raw_fd(),
            c"".as_ptr(),
            AT_RECURSIVE | libc::AT_EMPTY_PATH as libc::c_uint,
            &attr as *const MountAttr,
            std::mem::size_of::<MountAttr>(),
        )
    };
    if rc != 0 {
        return Err(last_error(
            "mount_setattr(RDONLY) on the detached clone of",
            source,
        ));
    }
    attach_tree(tree, target)
}

/// Recreate `target` (as a directory, or an empty file when `like_file`) so a
/// mount can be attached to it after its parent was covered.
pub fn ensure_mountpoint(target: &Path, like_file: bool) -> Result<()> {
    if like_file {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if !target.exists() {
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(target)?;
        }
    } else {
        std::fs::create_dir_all(target)?;
    }
    Ok(())
}

/// Make `path` a mount of its own by recursively bind-mounting it onto itself,
/// so a later flag change applies to exactly this subtree and never widens to
/// the filesystem that contains it.
pub fn bind_onto_itself(path: &Path) -> Result<()> {
    mount(
        Some(path),
        path,
        None::<&str>,
        MsFlags::MS_BIND | MsFlags::MS_REC,
        None::<&str>,
    )
    .map_err(|e| Error::Mount(format!("bind {} onto itself: {e}", path.display())))
}

/// Mount a fresh tmpfs at `target` with the given options.
pub fn mount_tmpfs(target: &Path, options: &str) -> Result<()> {
    mount(
        Some("tmpfs"),
        target,
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_NODEV,
        Some(options),
    )
    .map_err(|e| {
        Error::Mount(format!(
            "mount tmpfs on {} ({options}): {e}",
            target.display()
        ))
    })
}

/// Hide a regular file (or socket) by bind-mounting `/dev/null` over it.
pub fn hide_file(target: &Path) -> Result<()> {
    mount(
        Some("/dev/null"),
        target,
        None::<&str>,
        MsFlags::MS_BIND,
        None::<&str>,
    )
    .map_err(|e| Error::Mount(format!("hide {} behind /dev/null: {e}", target.display())))
}

/// Mount an overlay on what `target`, opened from `named`, refers to. Its lower
/// layer is that place itself, and its upper/work directories live in `scratch`
/// (a tmpfs). The overlay clones the upper mount privately, so `scratch` may be
/// unmounted afterwards. The path `named` is not resolved again.
pub fn mount_ephemeral_overlay(
    target: BorrowedFd<'_>,
    named: &Path,
    scratch: &Path,
    index: usize,
) -> Result<()> {
    let upper = scratch.join(format!("upper{index}"));
    let work = scratch.join(format!("work{index}"));
    std::fs::create_dir_all(&upper)?;
    std::fs::create_dir_all(&work)?;
    mount_overlay(&opened_path(target), named, &upper, &work)
}

/// Mount an overlay at `target` whose lower layer is `target` itself, with
/// the given existing `upper` and `work` directories (one filesystem, not
/// inside `target`). The overlay holds its own reference to the upper
/// layer, so the directories' path may be hidden afterwards. `EINVAL` when
/// a locked mount (one the sandbox's user namespace inherited) lies below
/// `target`.
pub fn mount_overlay_on_itself(target: &Path, upper: &Path, work: &Path) -> Result<()> {
    mount_overlay(target, target, upper, work)
}

/// Mount an overlay on `place`, which is its lower layer too. An error calls it
/// `named`.
fn mount_overlay(place: &Path, named: &Path, upper: &Path, work: &Path) -> Result<()> {
    for p in [named, upper, work] {
        // overlayfs splits its option string on ',' and ':'.
        if p.as_os_str().as_bytes().iter().any(|b| matches!(b, b',' | b':' | b'\\')) {
            return Err(Error::Overlay(format!(
                "path unsupported in an overlay option string: {}",
                p.display()
            )));
        }
    }
    // `userxattr`: an overlay mounted inside a user namespace must keep its
    // metadata in `user.overlay.*` xattrs (the kernel refuses `trusted.*`
    // there); see Documentation/filesystems/overlayfs.rst, "Non-standard
    // behavior" / userxattr.
    let options = format!(
        "userxattr,lowerdir={},upperdir={},workdir={}",
        place.display(),
        upper.display(),
        work.display()
    );
    mount(
        Some("overlay"),
        place,
        Some("overlay"),
        MsFlags::empty(),
        Some(options.as_str()),
    )
    .map_err(|e| Error::Overlay(format!("mount overlay on {}: {e}", named.display())))
}

/// Lazily unmount `target` and remove its (now empty) mountpoint directory.
pub fn detach(target: &Path) -> Result<()> {
    nix::mount::umount2(target, nix::mount::MntFlags::MNT_DETACH)
        .map_err(|e| Error::Mount(format!("detach {}: {e}", target.display())))?;
    let _ = std::fs::remove_dir(target);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The snapshot directories: `.zfs` of each ZFS mount point once,
    /// `.snapshot` of NFS and SMB mounts, none for other types, with
    /// mountinfo's octal escapes undone.
    #[test]
    fn snapshot_dirs_come_from_the_mount_table_by_filesystem_type() {
        let mountinfo = "\
24 1 0:21 / / rw,relatime shared:1 - zfs zfs_root/root rw,xattr,posixacl
25 24 0:22 / /home rw,relatime shared:2 - zfs zfs_root/home rw
26 24 0:23 / /mnt/with\\040space rw - zfs pool/space rw
27 24 0:24 / /proc rw,nosuid - proc proc rw
28 24 0:25 / /net/share rw - nfs4 server:/export rw,vers=4.2
29 24 0:26 / /tmp rw - tmpfs tmpfs rw
30 25 0:22 / /home rw - zfs zfs_root/home rw
";
        assert_eq!(
            super::snapshot_dirs_of_mounts(mountinfo),
            vec![
                PathBuf::from("/.zfs"),
                PathBuf::from("/home/.zfs"),
                PathBuf::from("/mnt/with space/.zfs"),
                PathBuf::from("/net/share/.snapshot"),
            ]
        );
    }

    /// The mounts a writable area's re-opening walks: at or below the area
    /// only, with their ids, outermost mount point first and stacked mounts
    /// in mount order, with mountinfo's octal escapes undone.
    #[test]
    fn mounts_below_an_area_are_listed_with_ids_outermost_first_and_unescaped() {
        let mountinfo = "\
1 0 0:1 / / rw - ext4 /dev/root rw
2 1 0:2 / /ws rw - ext4 /dev/root rw
3 2 0:3 / /ws/a\\040b/state ro - tmpfs tmpfs rw
4 2 0:4 / /ws/a\\040b ro - tmpfs tmpfs rw
5 2 0:5 / /ws rw - ext4 /dev/root rw
6 1 0:6 / /wsx rw - ext4 /dev/root rw
";
        assert_eq!(
            super::mounts_at_or_below(mountinfo, Path::new("/ws")),
            vec![
                (2, PathBuf::from("/ws")),
                (5, PathBuf::from("/ws")),
                (4, PathBuf::from("/ws/a b")),
                (3, PathBuf::from("/ws/a b/state")),
            ]
        );
        assert_eq!(
            super::unescape_mountinfo("a\\134b\\011"),
            b"a\\b\t".to_vec()
        );
        // Not an escape: kept as written.
        assert_eq!(super::unescape_mountinfo("a\\9"), b"a\\9".to_vec());
    }

    /// The mount id of the filesystem `path` is on, as statx reports it.
    fn mount_id_of(path: &Path) -> u64 {
        let fd = open_directory_no_symlinks(path).expect("open");
        super::statx_mount_id(fd.as_fd()).expect("statx")
    }

    /// The raw `statx` call and its own `struct statx` read the same mount id
    /// the kernel reports for the descriptor in `/proc/self/fdinfo/<fd>`
    /// (`mnt_id:`, proc(5)), an independent source. Release dry run
    /// 47895189469 failed because `libc::statx` does not exist on musl;
    /// this pins the replacement against the kernel on every target.
    #[test]
    fn statx_mount_id_matches_the_kernels_fdinfo() {
        for path in ["/", "/proc", "/dev"] {
            let fd = open_directory_no_symlinks(Path::new(path)).expect("open");
            let fdinfo = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd()))
                .expect("fdinfo");
            let expected: u64 = fdinfo
                .lines()
                .find_map(|line| line.strip_prefix("mnt_id:"))
                .expect("fdinfo has mnt_id")
                .trim()
                .parse()
                .expect("mnt_id is a number");
            assert_eq!(
                super::statx_mount_id(fd.as_fd()).expect("statx"),
                expected,
                "{path}"
            );
        }
    }

    /// A listed mount point that became a symbolic link, or that sits below
    /// one, is not followed: it is unreachable, and the link's target (a
    /// directory on the very mount the listing names, so a followed link
    /// would pass the mount-id check) is never opened. Control: the target
    /// itself is reachable under the same id.
    #[test]
    fn a_symlink_planted_at_a_listed_mount_point_is_not_followed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical");
        let target = root.join("real");
        std::fs::create_dir_all(target.join("sub")).expect("target");
        std::os::unix::fs::symlink(&target, root.join("link")).expect("symlink");
        let id = mount_id_of(&root);
        for planted in [root.join("link"), root.join("link/sub")] {
            assert!(
                matches!(
                    super::open_listed_mount(&planted, id),
                    Ok(super::ListedMount::Unreachable(why)) if why.contains("symbolic link")
                ),
                "{} was followed",
                planted.display()
            );
        }
        assert!(matches!(
            super::open_listed_mount(&target, id),
            Ok(super::ListedMount::Reachable(_))
        ));
    }

    /// A listed mount that another mount now covers is skipped: the path
    /// reaches a mount with another id. Simulated by naming an id the path
    /// is not on; control, the right id is reachable. A vanished mount
    /// point is skipped too.
    #[test]
    fn a_covered_or_vanished_listed_mount_is_unreachable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical");
        let id = mount_id_of(&root);
        assert!(matches!(
            super::open_listed_mount(&root, id.wrapping_add(1_000_000)),
            Ok(super::ListedMount::Unreachable(why)) if why.contains("covered")
        ));
        assert!(matches!(
            super::open_listed_mount(&root, id),
            Ok(super::ListedMount::Reachable(_))
        ));
        assert!(matches!(
            super::open_listed_mount(&root.join("gone"), id),
            Ok(super::ListedMount::Unreachable(_))
        ));
    }

    #[test]
    fn overlay_rejects_option_string_separators() {
        let scratch = tempfile::tempdir().unwrap();
        let opened = std::fs::File::open(scratch.path()).unwrap();
        for bad in ["/a,b", "/a:b", "/a\\b"] {
            let err = mount_ephemeral_overlay(opened.as_fd(), Path::new(bad), scratch.path(), 0)
                .expect_err("separator accepted");
            assert!(
                err.to_string().contains("unsupported in an overlay option string"),
                "{bad}: {err}"
            );
        }
    }
}
