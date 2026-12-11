// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS: a root daemon's teardown of a FUSE host's AgentHarborFS mount,
//! never through a symbolic link the caller planted.
//!
//! SECURITY: the mount point is the caller's path, in directories the caller
//! owns. `umount <path>` or `diskutil unmount <path>` run as root resolve
//! every symbolic link along that path, so a caller who swaps a component for
//! a link gets root to unmount whatever mount the link names (issue
//! `issues/2026-12-10-the-root-daemon-unmounts-whatever-is-mounted-at-a-fuse-callers-mount-point.org`).
//! Darwin has no `/proc/self/fd` to anchor a path to a descriptor, so the
//! teardown here:
//!
//! 1. reaches the mount point's parent directory from `/`, one component at
//!    a time, without following any symbolic link that someone other than
//!    root could have planted (`crate::anchored_path`): a caller who swaps a
//!    directory it owns on the way for a link to another user's directory
//!    is refused, and does not get that user's mount unmounted (#549). Every
//!    later step goes through that descriptor, so renaming or replacing any
//!    ancestor after that cannot redirect it;
//! 2. inspects the last component with `fstatat(…, AT_SYMLINK_NOFOLLOW)`: a
//!    symbolic link is refused; a directory on the parent's own device has
//!    nothing mounted on it; otherwise the mount table (`getfsstat(2)` with
//!    `MNT_NOWAIT`, which asks no file system, so a wedged host cannot block
//!    it) names the file system whose id is that device. Only an
//!    AgentHarborFS mount that one of this daemon's hosts made is unmounted:
//!    its owner (`f_owner`, the uid that mounted it) must be the daemon's
//!    own uid, because on macOS the hosts run as the daemon (root) without a
//!    privilege drop. A look-alike that a user mounted is refused, as is any
//!    other file system. Which user may stop which host is the daemon's own
//!    record (`crate::teardown_authority`), not the mount table: every host's
//!    mount has the same owner, root;
//! 3. unmounts in a short-lived child whose working directory is the parent
//!    descriptor (`fchdir(2)`), calling `unmount(2)` on the single component.
//!    No ancestor is resolved again, and a directory a mount covers cannot be
//!    replaced while the mount is there. The child checks the component once
//!    more, immediately before `unmount(2)`, and stops if it is no longer the
//!    directory of that same device. The child keeps the daemon's own working
//!    directory, which other threads share, untouched.
//!
//! The residual window is the few instructions between the child's last
//! check and `unmount(2)`, and it needs the host's mount to disappear in
//! that instant, which on macOS only root can make happen.
//!
//! References: getfsstat(2), unmount(2), fstatat(2), fchdir(2)
//! (<https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/getfsstat.2.html>,
//! <https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/unmount.2.html>).

use crate::anchored_path::{fstat, fstatat_nofollow, open_parent_without_untrusted_links};
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::process::Stdio;

/// What is mounted on a mount point, judged through its parent's descriptor.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MountOnName {
    /// Nothing is mounted there (or nothing is there at all).
    Nothing,
    /// The last component is a symbolic link: never unmounted through.
    SymbolicLink,
    /// An AgentHarborFS FUSE mount one of this daemon's hosts made, whose
    /// file system id is `dev`.
    AgentHarborFs { dev: libc::dev_t },
    /// An AgentHarborFS-looking mount that uid `owner`, not one of this
    /// daemon's hosts, mounted.
    NotTheDaemons { owner: libc::uid_t },
    /// Another file system, which the daemon did not mount there.
    Foreign { fstype: String, source: String },
}

/// A mount point held as its parent directory's descriptor and its last
/// component.
pub(crate) struct AnchoredMountPoint {
    parent: OwnedFd,
    name: CString,
}

impl AnchoredMountPoint {
    /// Reach `mount_point`'s parent directory without following a link a
    /// non-root user could have planted (see the module documentation).
    /// `Ok(None)` when the parent does not exist, so nothing can be mounted
    /// at `mount_point`.
    pub(crate) fn open(mount_point: &Path) -> io::Result<Option<Self>> {
        Ok(
            open_parent_without_untrusted_links(mount_point)?.map(|anchored| Self {
                parent: anchored.directory,
                name: anchored.name,
            }),
        )
    }

    /// What is mounted on the last component, inside the parent directory.
    pub(crate) fn mount_on_name(&self) -> io::Result<MountOnName> {
        let parent = fstat(self.parent.as_raw_fd())?;
        let Some(entry) = fstatat_nofollow(self.parent.as_raw_fd(), &self.name)? else {
            return Ok(MountOnName::Nothing);
        };
        match entry.st_mode & libc::S_IFMT {
            libc::S_IFLNK => return Ok(MountOnName::SymbolicLink),
            libc::S_IFDIR => {}
            _ => return Ok(MountOnName::Nothing),
        }
        if entry.st_dev == parent.st_dev {
            return Ok(MountOnName::Nothing);
        }
        // The last component is the root of another file system.
        match mounted_file_system(entry.st_dev)? {
            // SAFETY: geteuid has no preconditions and cannot fail.
            Some(found) => Ok(classify(found, entry.st_dev, unsafe { libc::geteuid() })),
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the mount table has no entry for the file system on the mount point",
            )),
        }
    }

    /// Unmount the file system on the last component, which must still be
    /// the directory of device `dev`, from a child whose working directory is
    /// the parent descriptor.
    pub(crate) async fn unmount(&self, dev: libc::dev_t) -> io::Result<()> {
        let parent: RawFd = self.parent.as_raw_fd();
        let name = self.name.clone();
        let mut command = tokio::process::Command::new("/usr/bin/true");
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        // SAFETY: the closure runs in the forked child before `exec` and only
        // makes async-signal-safe system calls (`fchdir`, `fstatat`,
        // `unmount`) on memory allocated before the fork; building an
        // `io::Error` from an errno value does not allocate. A failure is
        // reported back as the error of `spawn`.
        unsafe {
            command.pre_exec(move || {
                if libc::fchdir(parent) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut entry: libc::stat = std::mem::zeroed();
                if libc::fstatat(
                    libc::AT_FDCWD,
                    name.as_ptr(),
                    &mut entry,
                    libc::AT_SYMLINK_NOFOLLOW,
                ) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                if entry.st_mode & libc::S_IFMT != libc::S_IFDIR || entry.st_dev != dev {
                    return Err(io::Error::from_raw_os_error(libc::ESTALE));
                }
                if libc::unmount(name.as_ptr(), 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        match command.spawn() {
            Ok(mut child) => {
                child.wait().await?;
                Ok(())
            }
            // The host's mount went away by itself in the meantime.
            Err(error) if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOENT)) => {
                Ok(())
            }
            Err(error) if error.raw_os_error() == Some(libc::ESTALE) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the mount point changed during teardown",
            )),
            Err(error) => Err(error),
        }
    }
}

/// Unmount the AgentHarborFS mount at `mount_point` as root, never through a
/// symbolic link (see the module documentation). Nothing mounted there is
/// success; a symbolic link or another file system is refused.
pub(crate) async fn unmount_agentharborfs_anchored(mount_point: &Path) -> Result<(), String> {
    let anchored = match AnchoredMountPoint::open(mount_point) {
        Ok(Some(anchored)) => anchored,
        Ok(None) => return Ok(()),
        Err(error) => {
            return Err(format!(
                "cannot open the directory that holds {}: {error}",
                mount_point.display()
            ));
        }
    };
    match anchored.mount_on_name() {
        Ok(MountOnName::Nothing) => Ok(()),
        Ok(MountOnName::SymbolicLink) => Err(format!(
            "refusing to unmount {}: it is a symbolic link",
            mount_point.display()
        )),
        Ok(MountOnName::Foreign { fstype, source }) => Err(format!(
            "refusing to unmount {}: the mount there is {fstype} from {source}, not AgentHarborFS",
            mount_point.display()
        )),
        Ok(MountOnName::NotTheDaemons { owner }) => Err(format!(
            "refusing to unmount {}: uid {owner} mounted the AgentHarborFS there, not one of \
             this daemon's hosts",
            mount_point.display()
        )),
        Ok(MountOnName::AgentHarborFs { dev }) => anchored.unmount(dev).await.map_err(|error| {
            format!(
                "failed to unmount AgentHarborFS at {}: {error}",
                mount_point.display()
            )
        }),
        Err(error) => Err(format!(
            "cannot tell what is mounted at {}: {error}",
            mount_point.display()
        )),
    }
}

/// A mount-table entry, as far as the teardown is concerned.
#[derive(Debug)]
pub(crate) struct MountedFileSystem {
    /// `f_fstypename`.
    fstype: String,
    /// `f_mntfromname`.
    source: String,
    /// `f_owner`: the uid that mounted it.
    owner: libc::uid_t,
}

/// What the file system `found`, mounted on the mount point with id `dev`,
/// is to a daemon whose hosts mount as `host_uid`: only an AgentHarborFS
/// mount that uid made is the daemon's to unmount.
fn classify(found: MountedFileSystem, dev: libc::dev_t, host_uid: libc::uid_t) -> MountOnName {
    if !is_agentharborfs(&found.fstype, &found.source) {
        return MountOnName::Foreign {
            fstype: found.fstype,
            source: found.source,
        };
    }
    if found.owner != host_uid {
        return MountOnName::NotTheDaemons { owner: found.owner };
    }
    MountOnName::AgentHarborFs { dev }
}

/// Whether a mount-table entry is an AgentHarborFS FUSE mount: a FUSE file
/// system (`macfuse`, `osxfuse`) whose source is the host's `fsname`
/// (`agentharborfs-fuse-host` mounts with `FSName("agentharborfs")`). The same
/// test the FUSE stress tool applies to macOS mounts.
fn is_agentharborfs(fstype: &str, source: &str) -> bool {
    fstype.to_ascii_lowercase().contains("fuse") && source.starts_with("agentharborfs")
}

/// The mount-table entry of the file system whose id is `dev` (the `st_dev`
/// of its root), from the kernel's cached mount table.
fn mounted_file_system(dev: libc::dev_t) -> io::Result<Option<MountedFileSystem>> {
    // SAFETY: a null buffer asks only for the number of mounted file systems.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    // Room for mounts made between the two calls.
    let capacity = usize::try_from(count).unwrap_or(0) + 16;
    let bytes = libc::c_int::try_from(capacity * std::mem::size_of::<libc::statfs>())
        .map_err(|_| io::Error::other("the mount table is too large"))?;
    let mut entries: Vec<libc::statfs> = Vec::with_capacity(capacity);
    // SAFETY: `entries` has room for `capacity` entries, which `bytes` states;
    // the kernel writes at most that many and returns how many it wrote.
    let filled = unsafe { libc::getfsstat(entries.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
    if filled < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel initialised the first `filled` entries, at most
    // `capacity`.
    unsafe { entries.set_len(usize::try_from(filled).unwrap_or(0).min(capacity)) };
    Ok(entries.iter().rev().find_map(|entry| {
        // `fsid_t` keeps its two words private; it is `#[repr(C)]` over
        // `[i32; 2]`, and the first word is the device its vnodes report as
        // `st_dev`.
        // SAFETY: both types are 8 bytes of plain integers.
        let fsid = unsafe { std::mem::transmute::<libc::fsid_t, [i32; 2]>(entry.f_fsid) };
        (fsid[0] == dev).then(|| MountedFileSystem {
            fstype: c_chars(&entry.f_fstypename),
            source: c_chars(&entry.f_mntfromname),
            owner: entry.f_owner,
        })
    }))
}

/// A NUL-terminated fixed-size `char` field as a string.
fn c_chars(field: &[libc::c_char]) -> String {
    let bytes: Vec<u8> = field.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::{AnchoredMountPoint, MountOnName, MountedFileSystem, classify, is_agentharborfs};

    #[test]
    fn only_an_agentharborfs_fuse_mount_is_recognised() {
        assert!(is_agentharborfs("macfuse", "agentharborfs"));
        assert!(is_agentharborfs("osxfuse", "agentharborfs"));
        assert!(!is_agentharborfs("apfs", "agentharborfs"));
        assert!(!is_agentharborfs("macfuse", "sshfs"));
    }

    /// Only an AgentHarborFS mount the daemon's hosts made (owned by the
    /// daemon's uid, as they run as the daemon) is the daemon's to unmount;
    /// one a user mounted is refused, whatever it calls itself (#549).
    #[test]
    fn only_a_mount_the_daemons_host_made_is_unmounted() {
        let found = |fstype: &str, owner| MountedFileSystem {
            fstype: fstype.to_string(),
            source: "agentharborfs".to_string(),
            owner,
        };
        assert_eq!(
            classify(found("macfuse", 0), 7, 0),
            MountOnName::AgentHarborFs { dev: 7 }
        );
        assert_eq!(
            classify(found("macfuse", 501), 7, 0),
            MountOnName::NotTheDaemons { owner: 501 }
        );
        assert!(matches!(
            classify(found("apfs", 0), 7, 0),
            MountOnName::Foreign { .. }
        ));
    }

    /// SECURITY regression (#549): a caller who swaps a directory it owns on
    /// the way to its mount point for a link to another user's directory is
    /// refused before anything is unmounted. As root the test hands the
    /// directory and the link to another uid, as they would be the caller's.
    #[tokio::test]
    async fn a_link_on_the_way_to_the_mount_point_is_never_followed() {
        use std::os::unix::ffi::OsStrExt;

        let temp = tempfile::tempdir().expect("tempdir");
        let base = temp.path().canonicalize().expect("canonical tempdir");
        let victim = base.join("victim");
        std::fs::create_dir_all(victim.join("mnt")).expect("create the other user's mount point");
        let caller = base.join("caller");
        std::fs::create_dir(&caller).expect("create the caller's directory");
        let link = caller.join("x");
        std::os::unix::fs::symlink(&victim, &link).expect("plant the link");
        // SAFETY: geteuid has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            for path in [&caller, &link] {
                let path_c = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("path");
                // SAFETY: `path_c` is NUL-terminated.
                assert_eq!(unsafe { libc::lchown(path_c.as_ptr(), 4242, 4242) }, 0);
            }
        }
        let refusal = super::unmount_agentharborfs_anchored(&link.join("mnt"))
            .await
            .expect_err("a link the caller planted must be refused");
        assert!(refusal.contains("refusing to follow"), "{refusal}");
    }

    /// A mount point the caller replaced with a symbolic link is refused, an
    /// ordinary directory has nothing mounted on it, and a missing one is
    /// nothing to unmount; none of these reach `unmount(2)`.
    #[tokio::test]
    async fn a_symbolic_link_is_never_unmounted_through() {
        let temp = tempfile::tempdir().expect("tempdir");
        let target = temp.path().join("target");
        std::fs::create_dir(&target).expect("create the link target");
        let link = temp.path().join("mnt");
        std::os::unix::fs::symlink("/", &link).expect("plant the link");

        let anchored = AnchoredMountPoint::open(&link).expect("open").expect("parent exists");
        assert_eq!(
            anchored.mount_on_name().expect("inspect"),
            MountOnName::SymbolicLink
        );
        let refusal = super::unmount_agentharborfs_anchored(&link)
            .await
            .expect_err("a symbolic link must be refused");
        assert!(refusal.contains("symbolic link"), "{refusal}");

        let anchored = AnchoredMountPoint::open(&target).expect("open").expect("parent exists");
        assert_eq!(
            anchored.mount_on_name().expect("inspect"),
            MountOnName::Nothing
        );
        super::unmount_agentharborfs_anchored(&temp.path().join("absent"))
            .await
            .expect("nothing there is nothing to unmount");
    }
}
