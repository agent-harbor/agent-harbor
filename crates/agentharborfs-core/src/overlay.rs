// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Overlay filesystem implementation for AgentHarborFS Core
//!
//! This module provides overlay functionality that allows AgentHarborFS to operate
//! as an overlay on top of an existing filesystem, with copy-on-write semantics.

use crate::error::{FsError, FsResult};
use crate::{Attributes, DirEntry, LinkKind, LowerFs, LowerObject};
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// Lexically normalize a path by resolving `.` and `..` components without touching the filesystem.
/// This is different from `canonicalize()` which requires the path to exist.
pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    let mut normal_components = 0usize;
    let is_absolute = path.is_absolute();

    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(std::path::MAIN_SEPARATOR_STR),
            Component::CurDir => {}
            Component::Normal(name) => {
                normalized.push(name);
                normal_components += 1;
            }
            Component::ParentDir => {
                if normal_components > 0 {
                    normalized.pop();
                    normal_components -= 1;
                } else if !is_absolute {
                    normalized.push("..");
                }
            }
        }
    }

    if normalized.as_os_str().is_empty() {
        if is_absolute {
            PathBuf::from(std::path::MAIN_SEPARATOR_STR)
        } else {
            PathBuf::from(".")
        }
    } else {
        normalized
    }
}

/// A host I/O error as the core reports it: `NotFound` for a missing
/// object, the error itself otherwise.
fn host_error(e: std::io::Error) -> FsError {
    if e.kind() == std::io::ErrorKind::NotFound {
        FsError::NotFound
    } else {
        FsError::Io(e)
    }
}

/// The host link at `path`, not followed: its target as stored and its kind,
/// or `Ok(None)` for an object that is no link.  On Windows this reads the
/// reparse data itself ([`crate::win_host_object::link`]) — the exact
/// SubstituteName, and a junction told apart from a directory symbolic link,
/// neither of which `std::fs::read_link` gives; elsewhere it is `readlink`.
pub(crate) fn host_link(path: &Path) -> std::io::Result<Option<(String, LinkKind)>> {
    #[cfg(windows)]
    {
        crate::win_host_object::link(path)
    }
    #[cfg(not(windows))]
    {
        if !std::fs::symlink_metadata(path)?.file_type().is_symlink() {
            return Ok(None);
        }
        let target = std::fs::read_link(path)?;
        Ok(Some((
            target.to_string_lossy().into_owned(),
            LinkKind::Symlink,
        )))
    }
}

/// Host filesystem implementation of LowerFs trait
/// This provides access to the underlying host filesystem for overlay operations.
pub struct HostLowerFs {
    root: std::path::PathBuf,
}

impl HostLowerFs {
    pub fn new(root: std::path::PathBuf) -> FsResult<Self> {
        // Ensure the root exists and is a directory
        let metadata = std::fs::metadata(&root)?;
        if !metadata.is_dir() {
            return Err(FsError::NotADirectory);
        }
        Ok(Self { root })
    }

    /// Convert an overlay path to a host filesystem path.
    ///
    /// Handles two cases:
    /// 1. Absolute paths that are already inside self.root (e.g., /Users/.../agentharborfs-mac/target/...)
    ///    -> Use the path directly after normalization
    /// 2. Overlay-relative paths (e.g., /target/debug/...) that need to be joined with root
    ///    -> Join with self.root after stripping leading /
    ///
    /// The path is first normalized to resolve `.` and `..` components, which is necessary
    /// because paths like `/root/subdir/../../target/debug/file` won't match starts_with()
    /// until normalized.
    fn to_host_path(&self, abs_path: &Path) -> PathBuf {
        let normalized = normalize_path(abs_path);
        if normalized.starts_with(&self.root) {
            // Path is already absolute and inside the root - use it directly
            normalized
        } else {
            // Relative overlay path - join with root
            self.root.join(normalized.strip_prefix("/").unwrap_or(&normalized))
        }
    }
}

impl LowerFs for HostLowerFs {
    fn host_path(&self, abs_path: &Path) -> Option<PathBuf> {
        Some(self.to_host_path(abs_path))
    }

    fn stat(&self, abs_path: &Path) -> FsResult<Attributes> {
        let host_path = self.to_host_path(abs_path);
        // Use symlink_metadata (lstat) to get symlink info without following
        // This is important for:
        // 1. Correctly detecting symlinks (is_symlink = true)
        // 2. Not failing on broken symlinks (metadata() would return NotFound)
        let metadata = std::fs::symlink_metadata(&host_path).map_err(|e| {
            // Convert io::ErrorKind::NotFound to FsError::NotFound for proper error handling
            if e.kind() == std::io::ErrorKind::NotFound {
                FsError::NotFound
            } else {
                FsError::Io(e)
            }
        })?;
        let to_parts = |time: std::io::Result<std::time::SystemTime>| {
            let ts = time.unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            match ts.duration_since(std::time::SystemTime::UNIX_EPOCH) {
                Ok(dur) => (dur.as_secs() as i64, dur.subsec_nanos()),
                Err(_) => (0, 0),
            }
        };

        // Convert std::fs::Metadata to our Attributes
        let file_type = metadata.file_type();
        let len = metadata.len();
        let (atime_sec, atime_nsec) = to_parts(metadata.accessed());
        let (mtime_sec, mtime_nsec) = to_parts(metadata.modified());
        let (created_sec, created_nsec) = to_parts(metadata.created());
        let times = crate::FileTimes {
            atime: atime_sec,
            atime_nsec,
            mtime: mtime_sec,
            mtime_nsec,
            ctime: created_sec,
            ctime_nsec: created_nsec,
            birthtime: created_sec,
            birthtime_nsec: created_nsec,
        };

        #[cfg(unix)]
        let mode_bits = metadata.permissions().mode() & 0o7777;
        #[cfg(not(unix))]
        let mode_bits = 0o777;

        let mode_from_bits = |read: u32, write: u32, exec: u32| crate::FileMode {
            read: (mode_bits & read) != 0,
            write: (mode_bits & write) != 0,
            exec: (mode_bits & exec) != 0,
        };

        #[cfg(unix)]
        let (uid, gid) = (metadata.uid(), metadata.gid());
        #[cfg(not(unix))]
        let (uid, gid) = (0, 0);

        Ok(Attributes {
            len,
            times,
            uid,
            gid,
            is_dir: file_type.is_dir(),
            is_symlink: file_type.is_symlink(),
            special_kind: None,
            nlink: 1,
            mode_user: mode_from_bits(0o400, 0o200, 0o100),
            mode_group: mode_from_bits(0o040, 0o020, 0o010),
            mode_other: mode_from_bits(0o004, 0o002, 0o001),
            mode_bits,
        })
    }

    fn open_ro(&self, abs_path: &Path) -> FsResult<Box<dyn Read + Send>> {
        let host_path = self.to_host_path(abs_path);
        let file = std::fs::File::open(&host_path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                FsError::NotFound
            } else {
                FsError::Io(e)
            }
        })?;
        Ok(Box::new(file))
    }

    fn readdir(&self, abs_dir: &Path) -> FsResult<Vec<DirEntry>> {
        let host_path = self.to_host_path(abs_dir);
        let entries = std::fs::read_dir(&host_path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                FsError::NotFound
            } else {
                FsError::Io(e)
            }
        })?;

        let mut result = Vec::new();
        for entry in entries {
            let entry = entry?;
            let file_name = entry.file_name().to_string_lossy().to_string();
            let metadata = entry.metadata()?;

            // A link's kind from its reparse tag where the host has one: a
            // junction is listed as a junction, as the host lists it.
            let link_kind = if metadata.is_symlink() {
                host_link(&entry.path())
                    .ok()
                    .flatten()
                    .map(|(_, kind)| kind)
                    .or_else(|| LinkKind::of_host_file_type(&metadata.file_type()))
            } else {
                None
            };
            result.push(DirEntry {
                name: file_name,
                is_dir: metadata.is_dir(),
                is_symlink: metadata.is_symlink(),
                len: metadata.len(),
                link_kind,
            });
        }

        Ok(result)
    }

    #[cfg(windows)]
    fn identity(&self, abs_path: &Path) -> FsResult<Option<crate::LowerIdentity>> {
        let host_path = self.to_host_path(abs_path);
        match crate::win_host_object::query(&host_path) {
            Ok(object) => Ok(Some(crate::LowerIdentity {
                file_index: object.file_index,
                links: object.links,
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(FsError::NotFound),
            Err(e) => Err(FsError::Io(e)),
        }
    }

    #[cfg(windows)]
    fn identities_in(&self, abs_dir: &Path) -> FsResult<Vec<(String, crate::LowerIdentity)>> {
        let host_path = self.to_host_path(abs_dir);
        match crate::win_host_object::list_dir(&host_path) {
            // A listing carries no link count; a name that has others is
            // found out when it is copied up (`FsCore::copy_up_from_lower`
            // asks [`LowerFs::identity`]), which is the only time it matters.
            Ok(entries) => Ok(entries
                .into_iter()
                .map(|e| {
                    (
                        e.name,
                        crate::LowerIdentity {
                            file_index: e.file_index,
                            links: 1,
                        },
                    )
                })
                .collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(FsError::NotFound),
            Err(e) => Err(FsError::Io(e)),
        }
    }

    #[cfg(windows)]
    fn file_attributes(&self, abs_path: &Path) -> FsResult<Option<u32>> {
        crate::win_host_object::attributes(&self.to_host_path(abs_path))
            .map(Some)
            .map_err(host_error)
    }

    #[cfg(windows)]
    fn metadata(&self, abs_path: &Path) -> FsResult<Option<crate::ObjectMetadata>> {
        crate::win_host_object::query(&self.to_host_path(abs_path))
            .map(|object| Some(object.metadata()))
            .map_err(host_error)
    }

    #[cfg(windows)]
    fn metadata_in(&self, abs_dir: &Path) -> FsResult<Vec<(String, crate::ObjectMetadata)>> {
        crate::win_host_object::list_dir(&self.to_host_path(abs_dir))
            .map(|entries| {
                entries
                    .into_iter()
                    .map(|e| {
                        let metadata = e.metadata();
                        (e.name, metadata)
                    })
                    .collect()
            })
            .map_err(host_error)
    }

    /// One attribute query on Windows decides every name that is no
    /// reparse point — the common case — and only a reparse point pays for
    /// reading its reparse data.
    fn lookup(&self, abs_path: &Path) -> FsResult<LowerObject> {
        let host_path = self.to_host_path(abs_path);
        #[cfg(windows)]
        let is_dir = {
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
            };
            let attributes = crate::win_host_object::attributes(&host_path).map_err(host_error)?;
            if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                if let Some((target, kind)) = host_link(&host_path).map_err(host_error)? {
                    return Ok(LowerObject::Link { target, kind });
                }
            }
            attributes & FILE_ATTRIBUTE_DIRECTORY != 0
        };
        #[cfg(not(windows))]
        let is_dir = {
            let metadata = std::fs::symlink_metadata(&host_path).map_err(host_error)?;
            if metadata.file_type().is_symlink() {
                if let Some((target, kind)) = host_link(&host_path).map_err(host_error)? {
                    return Ok(LowerObject::Link { target, kind });
                }
            }
            metadata.is_dir()
        };
        Ok(if is_dir {
            LowerObject::Directory
        } else {
            LowerObject::Other
        })
    }

    fn readlink(&self, abs_path: &Path) -> FsResult<PathBuf> {
        let host_path = self.to_host_path(abs_path);
        std::fs::read_link(&host_path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                FsError::NotFound
            } else {
                FsError::Io(e)
            }
        })
    }

    fn getxattr(&self, _abs_path: &Path, _name: &str) -> FsResult<Vec<u8>> {
        // Simplified implementation for testing - xattrs not supported
        Err(FsError::Unsupported)
    }

    fn listxattr(&self, _abs_path: &Path) -> FsResult<Vec<String>> {
        // Simplified implementation for testing - xattrs not supported
        Err(FsError::Unsupported)
    }
}

/// Create a LowerFs instance from overlay configuration
pub fn create_lower_fs(lower_root: &Path) -> FsResult<Box<dyn LowerFs>> {
    Ok(Box::new(HostLowerFs::new(lower_root.to_path_buf())?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Verifies basic HostLowerFs operations: stat, open_ro, and readdir.
    #[test]
    fn test_host_lower_fs_basic() {
        let temp_dir = TempDir::new().unwrap();
        let test_file = temp_dir.path().join("test.txt");

        // Create a test file
        std::fs::write(&test_file, b"lower content").unwrap();

        let lower_fs = HostLowerFs::new(temp_dir.path().to_path_buf()).unwrap();

        // Test stat
        let attrs = lower_fs.stat(Path::new("/test.txt")).unwrap();
        assert_eq!(attrs.len, 13);
        assert!(!attrs.is_dir);
        assert!(!attrs.is_symlink);

        // Test open_ro
        let mut reader = lower_fs.open_ro(Path::new("/test.txt")).unwrap();
        let mut content = String::new();
        reader.read_to_string(&mut content).unwrap();
        assert_eq!(content, "lower content");

        // Test readdir
        let entries = lower_fs.readdir(Path::new("/")).unwrap();
        assert!(entries.iter().any(|e| e.name == "test.txt"));
    }

    /// Verifies path normalization resolves `.` and `..` components correctly.
    #[test]
    fn test_normalize_path() {
        // Basic path should remain unchanged
        assert_eq!(
            normalize_path(Path::new("/usr/bin/ls")),
            PathBuf::from("/usr/bin/ls")
        );

        // Single .. should be resolved
        assert_eq!(
            normalize_path(Path::new("/usr/bin/../lib")),
            PathBuf::from("/usr/lib")
        );

        // Multiple .. should be resolved
        assert_eq!(
            normalize_path(Path::new("/a/b/c/../../d")),
            PathBuf::from("/a/d")
        );

        // . should be removed
        assert_eq!(
            normalize_path(Path::new("/usr/./bin/./ls")),
            PathBuf::from("/usr/bin/ls")
        );

        // Complex path with both . and ..
        assert_eq!(
            normalize_path(Path::new("/a/b/./c/../d/./e/../f")),
            PathBuf::from("/a/b/d/f")
        );

        // The exact path from the failing test
        assert_eq!(
            normalize_path(Path::new(
                "/Users/zahary/blocksense/agent-harbor/agentharborfs-mac/tests/fs-snapshots-test-harness/../../target/debug/fs-snapshots-harness-driver"
            )),
            PathBuf::from(
                "/Users/zahary/blocksense/agent-harbor/agentharborfs-mac/target/debug/fs-snapshots-harness-driver"
            )
        );
    }

    /// Tests that paths with `..` inside the root resolve correctly.
    #[test]
    fn test_to_host_path_with_parent_dirs() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path().to_path_buf();

        // Create a subdirectory structure and a file
        let subdir = root.join("subdir").join("nested");
        std::fs::create_dir_all(&subdir).unwrap();
        let test_file = root.join("target").join("debug");
        std::fs::create_dir_all(&test_file).unwrap();
        std::fs::write(test_file.join("binary"), b"content").unwrap();

        let lower_fs = HostLowerFs::new(root.clone()).unwrap();

        // Test that path with .. components inside root is resolved correctly
        // Path: /root/subdir/nested/../../target/debug/binary
        // Should resolve to: /root/target/debug/binary
        let path_with_dotdot = root
            .join("subdir")
            .join("nested")
            .join("..")
            .join("..")
            .join("target")
            .join("debug")
            .join("binary");

        let host_path = lower_fs.to_host_path(&path_with_dotdot);
        assert_eq!(host_path, root.join("target").join("debug").join("binary"));

        // Verify we can actually stat the file through this path
        let attrs = lower_fs.stat(&path_with_dotdot).unwrap();
        assert_eq!(attrs.len, 7); // "content" is 7 bytes
    }
}
