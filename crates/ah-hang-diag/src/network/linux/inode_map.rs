// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inode-to-process mapping via `/proc/<pid>/fd` inspection.
//!
//! This module provides functionality to map socket inodes to processes by
//! reading the symlinks in `/proc/<pid>/fd`. Each file descriptor that points
//! to a socket has a symlink target of the form `socket:[<inode>]`.
//!
//! # Linux Procfs Reference
//!
//! - `/proc/[pid]/fd/`: Directory containing symbolic links for each open file descriptor
//! - Socket symlinks have the format: `socket:[12345]` where `12345` is the socket inode
//!
//! See: <https://man7.org/linux/man-pages/man5/proc.5.html>

use crate::network::NetworkDiagError;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::Instant;

/// Prefix for socket symlink targets in procfs.
const SOCKET_PREFIX: &str = "socket:[";

/// Suffix for socket symlink targets in procfs.
const SOCKET_SUFFIX: &str = "]";

/// Result of building an inode set for a process.
#[derive(Debug)]
pub struct ProcessSocketInodes {
    /// Set of socket inodes owned by the process.
    pub inodes: HashSet<u64>,

    /// Number of file descriptors that couldn't be read (permission issues, etc.).
    pub errors: usize,
}

impl ProcessSocketInodes {
    /// Creates an empty result.
    pub fn empty() -> Self {
        Self {
            inodes: HashSet::new(),
            errors: 0,
        }
    }

    /// Returns true if the given inode is owned by this process.
    pub fn contains(&self, inode: u64) -> bool {
        self.inodes.contains(&inode)
    }

    /// Returns the number of socket inodes found.
    pub fn len(&self) -> usize {
        self.inodes.len()
    }

    /// Returns true if no socket inodes were found.
    pub fn is_empty(&self) -> bool {
        self.inodes.is_empty()
    }
}

/// Builds a set of socket inodes for the given process.
///
/// This function reads all file descriptors in `/proc/<pid>/fd/` and extracts
/// the inode numbers from any socket symlinks. These inodes can then be matched
/// against the socket entries in `/proc/net/tcp` and `/proc/net/tcp6`.
///
/// # Arguments
///
/// * `pid` - The process ID to inspect
/// * `deadline` - Optional deadline after which the operation should stop
///
/// # Returns
///
/// A `ProcessSocketInodes` containing all socket inodes owned by the process.
///
/// # Errors
///
/// Returns `NetworkDiagError::ProcessNotFound` if the process doesn't exist,
/// or `NetworkDiagError::PermissionDenied` if we can't access the fd directory.
///
/// # Example
///
/// ```ignore
/// use ah_hang_diag::network::linux::inode_map::build_inode_set;
/// use std::process;
///
/// let pid = process::id();
/// let result = build_inode_set(pid, None)?;
/// println!("Process has {} socket inodes", result.len());
/// ```
pub fn build_inode_set(
    pid: u32,
    deadline: Option<Instant>,
) -> Result<ProcessSocketInodes, NetworkDiagError> {
    let fd_path = format!("/proc/{}/fd", pid);
    let fd_dir = Path::new(&fd_path);

    // Check if the process exists by verifying the fd directory exists
    if !fd_dir.exists() {
        return Err(NetworkDiagError::ProcessNotFound(pid));
    }

    let entries = match fs::read_dir(fd_dir) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                return Err(NetworkDiagError::permission(format!(
                    "cannot read /proc/{}/fd: {}",
                    pid, e
                )));
            }
            // For ENOENT, the process may have just exited
            if e.kind() == std::io::ErrorKind::NotFound {
                return Err(NetworkDiagError::ProcessNotFound(pid));
            }
            return Err(NetworkDiagError::io(format!(
                "failed to read /proc/{}/fd: {}",
                pid, e
            )));
        }
    };

    let mut result = ProcessSocketInodes {
        inodes: HashSet::new(),
        errors: 0,
    };

    for entry in entries {
        // Check deadline if provided
        if let Some(dl) = deadline {
            if Instant::now() >= dl {
                return Err(NetworkDiagError::Timeout);
            }
        }

        let entry = match entry {
            Ok(e) => e,
            Err(_) => {
                result.errors += 1;
                continue;
            }
        };

        // Read the symlink target to see if it's a socket
        let link_target = match fs::read_link(entry.path()) {
            Ok(target) => target,
            Err(_) => {
                // Could be permission denied, or fd was closed
                result.errors += 1;
                continue;
            }
        };

        // Check if this is a socket symlink: "socket:[<inode>]"
        if let Some(inode) = parse_socket_inode(&link_target) {
            result.inodes.insert(inode);
        }
    }

    Ok(result)
}

/// Parses a socket inode from a symlink target.
///
/// Socket symlinks in `/proc/<pid>/fd/` have the format `socket:[<inode>]`,
/// where `<inode>` is the decimal inode number.
///
/// # Arguments
///
/// * `target` - The symlink target path
///
/// # Returns
///
/// The inode number if the path is a socket symlink, or `None` otherwise.
///
/// # Examples
///
/// ```ignore
/// use std::path::Path;
/// use ah_hang_diag::network::linux::inode_map::parse_socket_inode;
///
/// let target = Path::new("socket:[12345]");
/// assert_eq!(parse_socket_inode(target), Some(12345));
///
/// let target = Path::new("/dev/null");
/// assert_eq!(parse_socket_inode(target), None);
/// ```
pub fn parse_socket_inode(target: &Path) -> Option<u64> {
    let s = target.to_str()?;

    // Check for "socket:[" prefix and "]" suffix
    if !s.starts_with(SOCKET_PREFIX) || !s.ends_with(SOCKET_SUFFIX) {
        return None;
    }

    // Extract the inode number between "socket:[" and "]"
    let inode_str = &s[SOCKET_PREFIX.len()..s.len() - SOCKET_SUFFIX.len()];

    // Parse as u64
    inode_str.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_parse_socket_inode_valid() {
        let path = PathBuf::from("socket:[12345]");
        assert_eq!(parse_socket_inode(&path), Some(12345));

        let path = PathBuf::from("socket:[0]");
        assert_eq!(parse_socket_inode(&path), Some(0));

        let path = PathBuf::from("socket:[18446744073709551615]");
        assert_eq!(parse_socket_inode(&path), Some(u64::MAX));
    }

    #[test]
    fn test_parse_socket_inode_invalid() {
        // Not a socket
        let path = PathBuf::from("/dev/null");
        assert_eq!(parse_socket_inode(&path), None);

        // Missing brackets
        let path = PathBuf::from("socket:12345");
        assert_eq!(parse_socket_inode(&path), None);

        // Wrong prefix
        let path = PathBuf::from("pipe:[12345]");
        assert_eq!(parse_socket_inode(&path), None);

        // Invalid number
        let path = PathBuf::from("socket:[abc]");
        assert_eq!(parse_socket_inode(&path), None);

        // Empty
        let path = PathBuf::from("");
        assert_eq!(parse_socket_inode(&path), None);

        // Just the brackets
        let path = PathBuf::from("socket:[]");
        assert_eq!(parse_socket_inode(&path), None);
    }

    #[test]
    fn test_process_socket_inodes_methods() {
        let mut result = ProcessSocketInodes::empty();
        assert!(result.is_empty());
        assert_eq!(result.len(), 0);
        assert!(!result.contains(12345));

        result.inodes.insert(12345);
        assert!(!result.is_empty());
        assert_eq!(result.len(), 1);
        assert!(result.contains(12345));
        assert!(!result.contains(67890));
    }

    /// A descriptor whose link cannot be read is counted in `errors` and
    /// skipped, and the scan still finds the process's sockets: `errors` is the
    /// "Number of file descriptors that couldn't be read", and a failed
    /// `read_link` ("Could be permission denied, or fd was closed") moves on to
    /// the next descriptor (`build_inode_set`). The unreadable descriptors are
    /// a directory and a file whose absolute paths exceed `PATH_MAX`, so the
    /// kernel cannot render their `/proc/self/fd` links (`ENAMETOOLONG`).
    #[test]
    fn build_inode_set_counts_unreadable_fds_and_still_finds_sockets() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::net::UnixStream;

        // Each level is created through the previous level's descriptor, so no
        // path handed to the kernel is long while the absolute path grows past
        // PATH_MAX (4096 bytes).
        let root = tempfile::tempdir().expect("create a temp dir");
        let name = "d".repeat(100);
        let mut dir = fs::File::open(root.path()).expect("open the temp dir");
        for _ in 0..50 {
            let child = format!("/proc/self/fd/{}/{name}", dir.as_raw_fd());
            fs::create_dir(&child).expect("create a nested directory");
            dir = fs::File::open(child).expect("open the nested directory");
        }
        let leaf = format!("/proc/self/fd/{}/leaf", dir.as_raw_fd());
        let _deep_file = fs::File::create(leaf).expect("create a file past PATH_MAX");

        let (socket, _peer) = UnixStream::pair().expect("create a socket pair");
        let socket_link = format!("/proc/self/fd/{}", socket.as_raw_fd());
        let inode = fs::metadata(socket_link).expect("stat our socket").ino();

        let result = build_inode_set(std::process::id(), None).expect("scan our own fds");
        assert!(
            result.errors >= 2,
            "the deep directory and file must both count as unreadable"
        );
        assert!(
            result.contains(inode),
            "socket {inode} missing from {:?}",
            result.inodes
        );
    }
}
