// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Writable directories pinned by descriptor when they are validated, so that
//! the sandbox mounts exactly the directory that was validated, whatever has
//! happened to its path since.
//!
//! Spec: `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §29 ("Workspace
//! pinning").
//!
//! # The window this closes
//!
//! A session sandbox validates its workspace once (it exists, is a directory,
//! and, for a delegated agent, is a canonical direct child of the workspace
//! root owned by the server's user), but every command builds a fresh sandbox
//! long afterwards. Mounting the workspace by path at each launch resolves
//! the path again, so whoever can rename the workspace or one of its
//! ancestors could swap in a symlink (or another directory) in between and
//! redirect the sandbox's only writable bind, for example to the server's own
//! home directory.
//!
//! # How
//!
//! [`PinnedDirectory::open`] opens the directory with `openat2(O_PATH,
//! RESOLVE_NO_SYMLINKS)` at validation time; the descriptor names the
//! directory itself, and keeps its inode alive, so its device and inode
//! numbers identify it for as long as it is held. Each launch passes the
//! descriptor to the setup helper, which cannot mount *from* it: the kernel
//! clones only mounts of the caller's own mount namespace (`open_tree(2)`
//! and a `/proc/self/fd/N` bind both fail with `EINVAL` for a descriptor
//! opened in the supervisor's namespace). Instead, inside the sandbox's mount
//! namespace, the helper walks the path again with `RESOLVE_NO_SYMLINKS`,
//! requires the directory it reaches to have the pinned descriptor's device
//! and inode, and then mounts *from that verified descriptor* (and enters the
//! working directory through it), never by path. Check and use are the same
//! descriptor, so there is no window between them; a swapped workspace fails
//! the launch closed. Before the workload executes, the helper checks once
//! more that the path still reaches the pinned directory.

use std::os::fd::{AsFd as _, AsRawFd as _, BorrowedFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sandbox_fs::mount_api;

use crate::Result;
use crate::error::Error;

/// A directory opened (`O_PATH`, no symlink in its path) and identified by its
/// device and inode numbers when it was validated.
///
/// Cheap to clone: clones share the descriptor, which is closed when the last
/// one is dropped. The descriptor is close-on-exec; a launch hands it to the
/// setup helper only (see the module documentation).
#[derive(Debug, Clone)]
pub struct PinnedDirectory {
    path: PathBuf,
    fd: Arc<OwnedFd>,
    identity: (u64, u64),
}

impl PinnedDirectory {
    /// Open the directory at the absolute `path`, refusing a path in which
    /// any component is a symbolic link (pass a canonical path).
    pub fn open(path: &Path) -> Result<Self> {
        let fd = mount_api::open_directory_no_symlinks(path).map_err(|e| {
            Error::Config(format!(
                "cannot pin {} (it must be a directory reached without symlinks): {e}",
                path.display()
            ))
        })?;
        let identity = mount_api::file_identity(fd.as_fd())
            .map_err(|e| Error::Config(format!("cannot pin {}: {e}", path.display())))?;
        Ok(Self {
            path: path.to_path_buf(),
            fd: Arc::new(fd),
            identity,
        })
    }

    /// The path the directory was opened at.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The pinned directory's `(device, inode)`.
    pub fn identity(&self) -> (u64, u64) {
        self.identity
    }

    /// The pinned descriptor (an `O_PATH` descriptor of the directory).
    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    /// Metadata of the pinned directory itself (not of whatever its path
    /// names now).
    pub fn metadata(&self) -> Result<std::fs::Metadata> {
        // `O_PATH` descriptors support fstat(2); `File::metadata` is fstat.
        let file = std::fs::File::from(self.fd.try_clone()?);
        Ok(file.metadata()?)
    }

    /// Check that the path still reaches the pinned directory without
    /// following a symlink.
    pub fn verify_path(&self) -> Result<()> {
        open_verified(&self.path, self.identity).map(drop)
    }
}

/// Open `path` without following symlinks and require it to be the directory
/// with `identity`. The returned descriptor is what callers mount from or
/// enter: never the path, which could change after this check.
fn open_verified(path: &Path, identity: (u64, u64)) -> Result<OwnedFd> {
    let refuse = |why: String| {
        Error::Execution(format!(
            "refusing to use {}: {why}; it is no longer the directory that was validated \
             (it was replaced, or a component of its path was swapped for a symlink)",
            path.display()
        ))
    };
    let fd = mount_api::open_directory_no_symlinks(path).map_err(|e| refuse(e.to_string()))?;
    let found = mount_api::file_identity(fd.as_fd()).map_err(|e| refuse(e.to_string()))?;
    if found != identity {
        return Err(refuse(format!(
            "it is device {} inode {}, not the pinned device {} inode {}",
            found.0, found.1, identity.0, identity.1
        )));
    }
    Ok(fd)
}

/// A pinned bind as it crosses into the setup helper: the target path and the
/// descriptor number. The descriptor's owner stays with the supervisor's
/// [`ProcessManager`](super::ProcessManager) (which keeps it open until the
/// launch has returned); the helper inherits the number, and takes the
/// identity from the descriptor itself rather than from the payload.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct PinnedBind {
    pub(super) target: PathBuf,
    pub(super) fd: RawFd,
    /// Keeps the descriptor open in the supervisor; absent in the helper.
    #[serde(skip)]
    _owner: Option<PinnedDirectory>,
}

impl PinnedBind {
    pub(super) fn new(dir: &PinnedDirectory) -> Self {
        Self {
            target: dir.path.clone(),
            fd: dir.fd.as_raw_fd(),
            _owner: Some(dir.clone()),
        }
    }

    /// The identity of the pinned directory, from the inherited descriptor.
    fn identity(&self) -> Result<(u64, u64)> {
        // SAFETY: the launcher keeps the descriptor open for the whole setup
        // (it is closed by `close` only, after the last use).
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        mount_api::file_identity(fd).map_err(|e| {
            Error::Execution(format!(
                "the pinned descriptor of {} is unusable: {e}",
                self.target.display()
            ))
        })
    }

    /// Open the target in the current mount namespace, verified to be the
    /// pinned directory.
    pub(super) fn open_verified(&self) -> Result<OwnedFd> {
        open_verified(&self.target, self.identity()?)
    }

    /// Bind the verified target onto itself; with `writable`, set or clear
    /// its read-only flag on the new mount only.
    pub(super) fn bind_onto_itself(&self, writable: Option<bool>) -> Result<()> {
        let dir = self.open_verified()?;
        mount_api::bind_directory_onto_itself(dir.as_fd(), writable).map_err(|e| {
            Error::Execution(format!(
                "bind the pinned directory {} onto itself: {e}",
                self.target.display()
            ))
        })
    }

    /// Make the verified target the working directory.
    pub(super) fn enter(&self) -> Result<()> {
        let dir = self.open_verified()?;
        nix::unistd::fchdir(dir.as_raw_fd()).map_err(|e| {
            Error::Execution(format!(
                "enter the pinned directory {}: {e}",
                self.target.display()
            ))
        })
    }

    /// Close the inherited descriptor (in the setup helper, once the mount
    /// tree is final).
    pub(super) fn close(&self) {
        let _ = nix::unistd::close(self.fd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pinned directory keeps its identity across a rename and refuses a
    /// path that now reaches a symlink or another directory.
    #[test]
    fn verification_follows_the_directory_not_the_path() {
        let root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        let ws = root.join("ws");
        std::fs::create_dir(&ws).unwrap();
        let pinned = PinnedDirectory::open(&ws).expect("pin");
        pinned.verify_path().expect("unchanged path verifies");
        let bind = PinnedBind::new(&pinned);
        bind.open_verified().expect("unchanged target verifies");

        // Renamed away, a symlink in its place: refused.
        std::fs::rename(&ws, root.join("moved")).unwrap();
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &ws).unwrap();
        let err = pinned.verify_path().expect_err("symlink accepted");
        assert!(err.to_string().contains("no longer the directory"), "{err}");
        // Another directory in its place: refused by identity.
        std::fs::remove_file(&ws).unwrap();
        std::fs::rename(&elsewhere, &ws).unwrap();
        let err = bind.open_verified().expect_err("other directory accepted");
        assert!(err.to_string().contains("not the pinned device"), "{err}");
        // The descriptor still names the original.
        assert_eq!(
            mount_api::file_identity(pinned.as_fd()).unwrap(),
            pinned.identity()
        );
        assert!(pinned.metadata().unwrap().is_dir());
    }

    /// Only absolute paths without symlinks can be pinned.
    #[test]
    fn pinning_refuses_symlinks_and_relative_paths() {
        let root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(root.path()).unwrap();
        std::fs::create_dir(root.join("dir")).unwrap();
        std::os::unix::fs::symlink(root.join("dir"), root.join("link")).unwrap();
        std::fs::create_dir(root.join("dir/inner")).unwrap();
        for bad in [
            root.join("link"),
            root.join("link/inner"),
            PathBuf::from("relative"),
        ] {
            assert!(
                matches!(PinnedDirectory::open(&bad), Err(Error::Config(_))),
                "{} must be refused",
                bad.display()
            );
        }
        std::fs::write(root.join("file"), "x").unwrap();
        assert!(PinnedDirectory::open(&root.join("file")).is_err());
        assert!(PinnedDirectory::open(&root.join("dir/inner")).is_ok());
    }
}
