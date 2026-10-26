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
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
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

/// Set (`readonly = true`) or clear the read-only flag on the mount at `path`
/// and every mount below it, in one `mount_setattr(AT_RECURSIVE)` call.
///
/// Only mount flags are touched: other (possibly locked) flags such as
/// `nosuid`/`nodev` are preserved, which a classic `MS_REMOUNT` in a user
/// namespace would have to reproduce exactly or fail with `EPERM`.
pub fn set_readonly_recursive(path: &Path, readonly: bool) -> Result<()> {
    let cpath = c_path(path)?;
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
            AT_RECURSIVE,
            &attr as *const MountAttr,
            std::mem::size_of::<MountAttr>(),
        )
    };
    if rc != 0 {
        let what = if readonly {
            "mount_setattr(RDONLY) on"
        } else {
            "mount_setattr(clear RDONLY) on"
        };
        return Err(last_error(what, path));
    }
    Ok(())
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

/// Attach a read-only recursive clone of the mount tree at `source` onto
/// `target`, like `bwrap --ro-bind`. The read-only flag is set on the
/// detached clone before it is attached, so the new mount is never writable,
/// not even briefly.
///
/// `target` is resolved like any mount target (symbolic links are followed);
/// a caller that must not bind over a link's destination checks that
/// `target` is canonical first.
pub fn bind_readonly(source: &Path, target: &Path) -> Result<()> {
    let tree = clone_tree(source)?;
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
    attach_tree(&tree, target)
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

/// Mount an overlay at `target` whose lower layer is `target` itself and
/// whose upper/work directories live in `scratch` (a tmpfs). The overlay
/// clones the upper mount privately, so `scratch` may be unmounted afterwards.
pub fn mount_ephemeral_overlay(target: &Path, scratch: &Path, index: usize) -> Result<()> {
    let upper = scratch.join(format!("upper{index}"));
    let work = scratch.join(format!("work{index}"));
    std::fs::create_dir_all(&upper)?;
    std::fs::create_dir_all(&work)?;
    for p in [target, upper.as_path(), work.as_path()] {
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
        target.display(),
        upper.display(),
        work.display()
    );
    mount(
        Some("overlay"),
        target,
        Some("overlay"),
        MsFlags::empty(),
        Some(options.as_str()),
    )
    .map_err(|e| Error::Overlay(format!("mount overlay on {}: {e}", target.display())))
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

    /// A path overlayfs would split (',', ':' or '\') is refused before any
    /// mount is attempted, with an error naming the path.
    #[test]
    fn overlay_rejects_option_string_separators() {
        let scratch = tempfile::tempdir().unwrap();
        for bad in ["/a,b", "/a:b", "/a\\b"] {
            let err = mount_ephemeral_overlay(Path::new(bad), scratch.path(), 0)
                .expect_err("separator accepted");
            assert!(
                err.to_string().contains("unsupported in an overlay option string"),
                "{bad}: {err}"
            );
        }
    }
}
