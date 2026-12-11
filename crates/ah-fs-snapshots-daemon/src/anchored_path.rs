// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reach a directory named by a caller's absolute path, as root, without
//! following a symbolic link that anyone but root could have planted.
//!
//! SECURITY: a FUSE caller names its mount point, and every directory on the
//! way to it that the caller owns can become a symbolic link at any moment.
//! Opening the mount point's parent by path resolves those links, so a
//! caller who swaps one for a link to another user's directory gets root to
//! act on that user's mount instead (issue #549). The walk here starts at
//! `/`, which only root owns, and opens one component at a time with
//! `openat(…, O_NOFOLLOW | O_DIRECTORY)` relative to the directory before
//! it, so no path is resolved twice and no caller's link is followed. The
//! only links it follows are ones only root could have made: owned by root,
//! in a directory that root owns and that neither its group nor others may
//! write. Those are the system's own (macOS `/tmp`, `/var` and `/etc`, which
//! point into `/private`), without which no ordinary mount point could be
//! reached. Any other link on the way is refused, as is `..`.
//!
//! References: openat(2), fstatat(2), readlinkat(2)
//! (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/openat.html>).

use std::collections::VecDeque;
use std::ffi::{CString, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

/// How many links the walk follows at most, like the kernel's own limit on
/// one path resolution (`MAXSYMLINKS`, 32 on macOS, 40 on Linux).
const MAX_LINKS: usize = 32;

/// A path's parent directory, reached without untrusted links, and its last
/// component.
#[derive(Debug)]
pub(crate) struct AnchoredParent {
    /// The parent directory.
    pub(crate) directory: OwnedFd,
    /// The last component of the path, to be looked up in `directory`.
    pub(crate) name: CString,
}

/// Open the parent directory of the absolute `path` from `/`, never
/// following a link someone other than root could have planted (see the
/// module documentation). `Ok(None)` when a directory on the way does not
/// exist, so nothing can be at `path`.
pub(crate) fn open_parent_without_untrusted_links(
    path: &Path,
) -> io::Result<Option<AnchoredParent>> {
    if !path.is_absolute() {
        return Err(invalid(format!(
            "{} is not an absolute path",
            path.display()
        )));
    }
    let mut pending: VecDeque<OsString> = components(path)?.into();
    let Some(name) = pending.pop_back() else {
        return Err(invalid(format!(
            "{} names no directory entry",
            path.display()
        )));
    };
    let name = CString::new(name.into_vec())
        .map_err(|_| invalid("the path contains an interior NUL byte".to_string()))?;

    let mut directory = open_root()?;
    let mut resolved = PathBuf::from("/");
    let mut links = 0;
    while let Some(component) = pending.pop_front() {
        let component_c = CString::new(component.as_bytes())
            .map_err(|_| invalid("the path contains an interior NUL byte".to_string()))?;
        let Some(entry) = fstatat_nofollow(directory.as_raw_fd(), &component_c)? else {
            return Ok(None);
        };
        match entry.st_mode & libc::S_IFMT {
            libc::S_IFLNK => {
                links += 1;
                if links > MAX_LINKS {
                    return Err(io::Error::from_raw_os_error(libc::ELOOP));
                }
                let holder = fstat(directory.as_raw_fd())?;
                if !only_root_could_have_made(&entry, &holder) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "refusing to follow the symbolic link {}: it is owned by uid {}, in \
                             a directory owned by uid {} with mode {:o}, so someone other than \
                             root could have planted it",
                            resolved.join(&component).display(),
                            entry.st_uid,
                            holder.st_uid,
                            holder.st_mode & 0o7777
                        ),
                    ));
                }
                let target = readlinkat(directory.as_raw_fd(), &component_c)?;
                let target = Path::new(&target);
                if target.is_absolute() {
                    directory = open_root()?;
                    resolved = PathBuf::from("/");
                }
                for (index, part) in components(target)?.into_iter().enumerate() {
                    pending.insert(index, part);
                }
            }
            libc::S_IFDIR => {
                let opened = openat_directory_nofollow(directory.as_raw_fd(), &component_c)?;
                let Some(opened) = opened else {
                    return Ok(None);
                };
                let status = fstat(opened.as_raw_fd())?;
                if status.st_dev != entry.st_dev || status.st_ino != entry.st_ino {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "{} changed while it was opened",
                            resolved.join(&component).display()
                        ),
                    ));
                }
                directory = opened;
                resolved.push(&component);
            }
            _ => return Err(io::Error::from_raw_os_error(libc::ENOTDIR)),
        }
    }
    Ok(Some(AnchoredParent { directory, name }))
}

/// Whether only root could have created the link `link` in the directory
/// `holder`: the link is root's, and so is the directory, which neither its
/// group nor others may write.
fn only_root_could_have_made(link: &libc::stat, holder: &libc::stat) -> bool {
    link.st_uid == 0 && holder.st_uid == 0 && holder.st_mode & 0o022 == 0
}

/// The normal components of `path`, refusing `..` (which would need the
/// walk to go back up through a directory it may not have reached by its
/// name) and skipping `/` and `.`.
fn components(path: &Path) -> io::Result<Vec<OsString>> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_os_string()),
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                return Err(invalid(format!("{} contains `..`", path.display())));
            }
            Component::Prefix(_) => {
                return Err(invalid(format!("{} has a prefix", path.display())));
            }
        }
    }
    Ok(parts)
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn open_root() -> io::Result<OwnedFd> {
    // SAFETY: the path is a NUL-terminated literal.
    let fd = unsafe {
        libc::open(
            c"/".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just returned by `open` and is owned by nothing else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `openat(dir, name, O_NOFOLLOW | O_DIRECTORY)`; `Ok(None)` when nothing is
/// there any more.
fn openat_directory_nofollow(dir: RawFd, name: &CString) -> io::Result<Option<OwnedFd>> {
    // SAFETY: `dir` is open for the duration of the call and `name` is a
    // valid NUL-terminated C string.
    let fd = unsafe {
        libc::openat(
            dir,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err(error);
    }
    // SAFETY: `fd` was just returned by `openat` and is owned by nothing else.
    Ok(Some(unsafe { OwnedFd::from_raw_fd(fd) }))
}

pub(crate) fn fstat(fd: RawFd) -> io::Result<libc::stat> {
    // SAFETY: `fd` is open for the duration of the call and `entry` is a
    // correctly sized output buffer.
    let mut entry: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut entry) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(entry)
}

/// `fstatat(dir, name, AT_SYMLINK_NOFOLLOW)`; `Ok(None)` when nothing is
/// there.
pub(crate) fn fstatat_nofollow(dir: RawFd, name: &CString) -> io::Result<Option<libc::stat>> {
    // SAFETY: `dir` is open for the duration of the call, `name` is a valid
    // NUL-terminated C string, and `entry` is a correctly sized output buffer.
    let mut entry: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir, name.as_ptr(), &mut entry, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(None);
        }
        return Err(error);
    }
    Ok(Some(entry))
}

fn readlinkat(dir: RawFd, name: &CString) -> io::Result<OsString> {
    let mut buffer = vec![0u8; libc::PATH_MAX as usize + 1];
    // SAFETY: `dir` is open, `name` is NUL-terminated and `buffer` has room
    // for the length passed.
    let length =
        unsafe { libc::readlinkat(dir, name.as_ptr(), buffer.as_mut_ptr().cast(), buffer.len()) };
    let length = usize::try_from(length).map_err(|_| io::Error::last_os_error())?;
    if length >= buffer.len() {
        return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    buffer.truncate(length);
    Ok(OsString::from_vec(buffer))
}

#[cfg(test)]
mod tests {
    use super::{AnchoredParent, open_parent_without_untrusted_links};
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    /// Whether the walk opened the directory `path` names now.
    fn opened(anchored: &AnchoredParent, path: &Path) -> bool {
        let directory = std::fs::File::from(anchored.directory.try_clone().expect("dup"));
        let opened = directory.metadata().expect("stat the opened directory");
        let expected = std::fs::metadata(path).expect("stat the expected directory");
        (opened.dev(), opened.ino()) == (expected.dev(), expected.ino())
    }

    /// A user who owns a directory on the way to its mount point.
    const CALLER: u32 = 4242;

    fn lchown(path: &Path, uid: u32) {
        let path_c = CString::new(path.as_os_str().as_bytes()).expect("path");
        // SAFETY: `path_c` is NUL-terminated.
        assert_eq!(
            unsafe { libc::lchown(path_c.as_ptr(), uid, uid) },
            0,
            "lchown {path:?}"
        );
    }

    /// SECURITY regression (#549): a caller who replaces a directory on the
    /// way to its mount point with a symbolic link to another user's
    /// directory must not get root to reach that user's mount through it.
    /// The walk refuses the link; the caller's own, real directory is still
    /// reached (the control: its own mount still tears down).
    #[test]
    fn a_link_the_caller_planted_on_the_way_to_its_mount_point_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let base = temp.path().canonicalize().expect("canonical tempdir");
        // Another user's mount point, and the caller's own.
        let victim = base.join("victim");
        std::fs::create_dir_all(victim.join("mnt")).expect("create the other user's mount point");
        let caller = base.join("caller");
        std::fs::create_dir_all(caller.join("own").join("mnt"))
            .expect("create the caller's mount point");
        // The caller swaps a directory it owns for a link to the victim's.
        let link = caller.join("x");
        std::os::unix::fs::symlink(&victim, &link).expect("plant the link");
        // SAFETY: geteuid has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            // As root, make the link and its directory the caller's, as they
            // would be; without root they are the test user's already.
            lchown(&caller, CALLER);
            lchown(&link, CALLER);
        }

        let refused = open_parent_without_untrusted_links(&link.join("mnt"))
            .expect_err("a link the caller planted must be refused");
        assert_eq!(
            refused.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{refused}"
        );
        assert!(
            refused.to_string().contains("refusing to follow"),
            "{refused}"
        );

        let own = open_parent_without_untrusted_links(&caller.join("own").join("mnt"))
            .expect("the caller's own mount point is reached")
            .expect("its parent exists");
        assert!(
            opened(&own, &caller.join("own")),
            "the walk opened another directory"
        );
        assert_eq!(own.name.as_bytes(), b"mnt");
        assert!(
            open_parent_without_untrusted_links(&base.join("absent").join("mnt"))
                .expect("a missing parent is not an error")
                .is_none()
        );
        assert!(open_parent_without_untrusted_links(Path::new("relative/mnt")).is_err());
        assert!(
            open_parent_without_untrusted_links(&caller.join("..").join("victim").join("mnt"))
                .is_err()
        );
    }

    /// A link only root could have made (root's own, in a directory root
    /// owns and nobody else may write) is followed, as macOS `/tmp` must be;
    /// the same link in a directory others may write is not.
    #[test]
    fn only_a_link_root_alone_could_have_made_is_followed() {
        if !crate::root_only_tests::running_as_root(
            "only_a_link_root_alone_could_have_made_is_followed",
        ) {
            return;
        }
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("tempdir");
        let base = temp.path().canonicalize().expect("canonical tempdir");
        let target = base.join("private").join("tmp");
        std::fs::create_dir_all(target.join("mnt")).expect("create the link target");
        let system = base.join("system");
        std::fs::create_dir(&system).expect("create a root-only directory");
        std::fs::set_permissions(&system, std::fs::Permissions::from_mode(0o755))
            .expect("make it root-only");
        std::os::unix::fs::symlink(&target, system.join("tmp")).expect("plant root's link");
        let shared = base.join("shared");
        std::fs::create_dir(&shared).expect("create a shared directory");
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o1777))
            .expect("make it world-writable");
        std::os::unix::fs::symlink(&target, shared.join("tmp")).expect("plant a link there");

        let followed = open_parent_without_untrusted_links(&system.join("tmp").join("mnt"))
            .expect("root's own link is followed")
            .expect("its target exists");
        assert!(
            opened(&followed, &target),
            "the walk did not reach the link's target"
        );
        let refused = open_parent_without_untrusted_links(&shared.join("tmp").join("mnt"))
            .expect_err("a link in a world-writable directory is refused");
        assert_eq!(
            refused.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{refused}"
        );
    }
}
