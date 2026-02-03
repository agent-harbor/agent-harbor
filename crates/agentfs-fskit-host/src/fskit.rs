// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FSKit implementation for macOS

use super::{FsKitAdapter, FsKitConfig};
use agentfs_core::error::FsResult;
use agentfs_core::{Attributes, BranchId, FileMode, FileTimes, OpenOptions};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

// Note: FSKit implementation requires macOS-specific frameworks
// These imports would be used in a real FSKit extension
// #[cfg(target_os = "macos")]
// use objc::{class, msg_send, sel, sel_impl};
// #[cfg(target_os = "macos")]
// use objc_foundation::{INSString, NSString};
// #[cfg(target_os = "macos")]
// use objc_id::Id;

/// M5: Classification of paths in the FSKit branch directory structure.
///
/// Paths are organized as:
/// - "/" - root directory containing "branches" and ".agentfs"
/// - "/branches" - container for all branches
/// - "/branches/<16-hex>" - root of a specific branch
/// - "/branches/<16-hex>/path/to/file" - files within a branch
/// - "/.agentfs" - control directory
/// - "/.agentfs/control" - control file for management operations
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedPath {
    /// Root directory "/"
    Root,
    /// The /branches container directory
    BranchesContainer,
    /// Root of a specific branch: /branches/<16-hex>
    BranchRoot(BranchId),
    /// Path within a branch: /branches/<16-hex>/path/to/file
    BranchPath(BranchId, PathBuf),
    /// The /.agentfs control directory
    ControlDir,
    /// The /.agentfs/control file
    ControlFile,
    /// Path does not exist or is invalid
    NotFound,
}

/// M5: Resolves a FSKit path to its classification in the branch directory structure.
///
/// # Path Structure
/// - "/" -> Root
/// - "/branches" -> BranchesContainer
/// - "/branches/<16-hex>" -> BranchRoot(BranchId)
/// - "/branches/<16-hex>/..." -> BranchPath(BranchId, PathBuf)
/// - "/.agentfs" -> ControlDir
/// - "/.agentfs/control" -> ControlFile
/// - Anything else -> NotFound
fn resolve_fskit_path(path: &Path) -> ResolvedPath {
    let components: Vec<_> = path.components().collect();

    // Root directory
    if components.is_empty()
        || (components.len() == 1 && components[0] == std::path::Component::RootDir)
    {
        return ResolvedPath::Root;
    }

    // Skip the root component if present
    let start = if matches!(components.first(), Some(std::path::Component::RootDir)) {
        1
    } else {
        0
    };

    if start >= components.len() {
        return ResolvedPath::Root;
    }

    let first = match components[start] {
        std::path::Component::Normal(s) => s,
        _ => return ResolvedPath::NotFound,
    };

    // Check for /branches
    if first == "branches" {
        if components.len() == start + 1 {
            // Exactly "/branches"
            return ResolvedPath::BranchesContainer;
        }

        // Extract branch ID from second component
        let branch_str = match components[start + 1] {
            std::path::Component::Normal(s) => s,
            _ => return ResolvedPath::NotFound,
        };

        let branch_str = match branch_str.to_str() {
            Some(s) => s,
            None => return ResolvedPath::NotFound,
        };

        // Parse as 16-hex BranchId
        let branch_id = match branch_str.parse::<BranchId>() {
            Ok(id) => id,
            Err(_) => return ResolvedPath::NotFound,
        };

        if components.len() == start + 2 {
            // Exactly "/branches/<id>"
            return ResolvedPath::BranchRoot(branch_id);
        }

        // Build path within branch from remaining components
        let mut branch_path = PathBuf::new();
        branch_path.push("/");
        for component in &components[(start + 2)..] {
            if let std::path::Component::Normal(s) = component {
                branch_path.push(s);
            } else {
                return ResolvedPath::NotFound;
            }
        }

        return ResolvedPath::BranchPath(branch_id, branch_path);
    }

    // Check for /.agentfs
    if first == ".agentfs" {
        if components.len() == start + 1 {
            // Exactly "/.agentfs"
            return ResolvedPath::ControlDir;
        }

        let second = match components[start + 1] {
            std::path::Component::Normal(s) => s,
            _ => return ResolvedPath::NotFound,
        };

        if second == "control" && components.len() == start + 2 {
            // Exactly "/.agentfs/control"
            return ResolvedPath::ControlFile;
        }

        return ResolvedPath::NotFound;
    }

    // Unknown path
    ResolvedPath::NotFound
}

/// M5: Generates a unique inode number for a node within a branch.
/// Algorithm: (branch_id.0.rotate_left(32)) ^ path_hash
/// This ensures different branches get different inode ranges.
///
/// Note: We use a hash of the path instead of node_id because the Attributes
/// struct doesn't contain node_id information. This still provides stable
/// and unique inodes across branches.
#[allow(dead_code)]
fn generate_inode(branch_id: BranchId, path: &Path) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    // On Unix (including macOS), OsStr is just bytes, so we can use to_string_lossy
    // or hash the Path itself which implements Hash
    path.hash(&mut hasher);
    let path_hash = hasher.finish();

    branch_id.0.rotate_left(32) ^ path_hash
}

/// FSKit item types (placeholder for future implementation)
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
enum FSItemType {
    Unknown = 0,
    File = 1,
    Directory = 2,
    SymbolicLink = 3,
}

/// FSKit file name wrapper (placeholder)
#[allow(dead_code)]
struct FsFileName {
    name: String,
}

#[allow(dead_code)]
impl FsFileName {
    fn from_string(s: &str) -> Self {
        Self {
            name: s.to_string(),
        }
    }

    fn as_str(&self) -> &str {
        &self.name
    }
}

/// FSKit item representation (simplified)
#[allow(dead_code)]
struct FsItem {
    adapter: Arc<FsKitAdapter>,
    path: String,
    attributes: Attributes,
}

#[allow(dead_code)]
impl FsItem {
    fn new(adapter: Arc<FsKitAdapter>, path: String, attributes: Attributes) -> Self {
        Self {
            adapter,
            path,
            attributes,
        }
    }
}

/// FSKit volume implementation (simplified)
pub struct FsVolume {
    #[allow(dead_code)]
    adapter: Arc<FsKitAdapter>,
}

impl FsVolume {
    fn new(adapter: Arc<FsKitAdapter>) -> Self {
        Self { adapter }
    }

    /// M5: Lookup an item in the filesystem.
    /// Handles virtual directories (/, /branches) and branch paths.
    #[allow(dead_code)]
    fn lookup_item(&self, path: &str) -> FsResult<Attributes> {
        let path = Path::new(path);
        let resolved = resolve_fskit_path(path);

        match resolved {
            ResolvedPath::Root => {
                // Root directory "/"
                self.make_virtual_dir_attr()
            }
            ResolvedPath::BranchesContainer => {
                // "/branches" directory
                self.make_virtual_dir_attr()
            }
            ResolvedPath::BranchRoot(branch_id) => {
                // "/branches/<id>" directory
                // Check if branch exists
                let branches = self.adapter.core().branch_list();
                if branches.iter().any(|b| b.id == branch_id) {
                    self.make_virtual_dir_attr()
                } else {
                    Err(agentfs_core::FsError::NotFound)
                }
            }
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                // "/branches/<id>/path/to/file"
                // Use getattr_in_branch to check if path exists
                let pid = agentfs_core::PID::new(0);
                self.adapter.core().getattr_in_branch(branch_id, &pid, &branch_path)
            }
            ResolvedPath::ControlDir => {
                // "/.agentfs" directory
                self.make_virtual_dir_attr()
            }
            ResolvedPath::ControlFile => {
                // "/.agentfs/control" file
                self.make_control_file_attr()
            }
            ResolvedPath::NotFound => Err(agentfs_core::FsError::NotFound),
        }
    }

    /// M5: Enumerate directory contents.
    /// Handles virtual directories (/, /branches) and branch directory contents.
    #[allow(dead_code)]
    fn enumerate_directory(&self, path: &str) -> FsResult<Vec<(String, bool)>> {
        let path = Path::new(path);
        let resolved = resolve_fskit_path(path);

        match resolved {
            ResolvedPath::Root => {
                // Root directory: list "branches" and ".agentfs"
                Ok(vec![
                    ("branches".to_string(), true),
                    (".agentfs".to_string(), true),
                ])
            }
            ResolvedPath::BranchesContainer => {
                // "/branches" directory: list all branch IDs
                let branches = self.adapter.core().branch_list();
                Ok(branches.into_iter().map(|b| (format!("{}", b.id), true)).collect())
            }
            ResolvedPath::BranchRoot(branch_id) | ResolvedPath::BranchPath(branch_id, _) => {
                // Branch directory: use opendir_in_branch + readdir loop
                let branch_path = match &resolved {
                    ResolvedPath::BranchRoot(_) => Path::new("/"),
                    ResolvedPath::BranchPath(_, p) => p.as_path(),
                    _ => unreachable!(),
                };

                let pid = agentfs_core::PID::new(0);
                let dir_handle =
                    self.adapter.core().opendir_in_branch(branch_id, &pid, branch_path)?;

                // Read all directory entries one at a time via readdir
                let mut entries = Vec::new();
                while let Some(entry) = self.adapter.core().readdir(&pid, dir_handle)? {
                    entries.push((entry.name, entry.is_dir));
                }

                self.adapter.core().closedir(&pid, dir_handle)?;
                Ok(entries)
            }
            ResolvedPath::ControlDir => {
                // "/.agentfs" directory: list "control" file
                Ok(vec![("control".to_string(), false)])
            }
            ResolvedPath::ControlFile => {
                // Control file is not a directory
                Err(agentfs_core::FsError::InvalidArgument)
            }
            ResolvedPath::NotFound => Err(agentfs_core::FsError::NotFound),
        }
    }

    /// M5: Helper to create attributes for virtual directories
    fn make_virtual_dir_attr(&self) -> FsResult<Attributes> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let secs = now.as_secs() as i64;
        let nsecs = now.subsec_nanos();

        Ok(Attributes {
            len: 0,
            times: FileTimes {
                atime: secs,
                atime_nsec: nsecs,
                mtime: secs,
                mtime_nsec: nsecs,
                ctime: secs,
                ctime_nsec: nsecs,
                birthtime: secs,
                birthtime_nsec: nsecs,
            },
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
            is_dir: true,
            is_symlink: false,
            special_kind: None,
            nlink: 2,
            mode_user: FileMode {
                read: true,
                write: true,
                exec: true,
            },
            mode_group: FileMode {
                read: true,
                write: false,
                exec: true,
            },
            mode_other: FileMode {
                read: true,
                write: false,
                exec: true,
            },
            mode_bits: 0o755,
        })
    }

    /// M5: Helper to create attributes for control file
    fn make_control_file_attr(&self) -> FsResult<Attributes> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let secs = now.as_secs() as i64;
        let nsecs = now.subsec_nanos();

        Ok(Attributes {
            len: 0,
            times: FileTimes {
                atime: secs,
                atime_nsec: nsecs,
                mtime: secs,
                mtime_nsec: nsecs,
                ctime: secs,
                ctime_nsec: nsecs,
                birthtime: secs,
                birthtime_nsec: nsecs,
            },
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
            is_dir: false,
            is_symlink: false,
            special_kind: None,
            nlink: 1,
            mode_user: FileMode {
                read: true,
                write: true,
                exec: false,
            },
            mode_group: FileMode {
                read: true,
                write: false,
                exec: false,
            },
            mode_other: FileMode {
                read: true,
                write: false,
                exec: false,
            },
            mode_bits: 0o644,
        })
    }

    /// Basic file operations for testing
    #[allow(dead_code)]
    fn create_file(&self, path: &str, branch_id: BranchId) -> FsResult<()> {
        // M5: Updated to use _in_branch variant
        let path_obj = Path::new(path);
        let resolved = resolve_fskit_path(path_obj);

        let (branch, branch_path) = match resolved {
            ResolvedPath::BranchPath(b, p) => (b, p),
            _ => return Err(agentfs_core::FsError::InvalidArgument),
        };

        // Verify branch matches requested branch
        if branch != branch_id {
            return Err(agentfs_core::FsError::InvalidArgument);
        }

        let opts = OpenOptions {
            read: true,
            write: true,
            create: true,
            truncate: false,
            append: false,
            share: vec![],
            stream: None,
        };
        let pid = agentfs_core::PID::new(0);
        let handle = self.adapter.core().create_in_branch(branch_id, &pid, &branch_path, &opts)?;
        self.adapter.core().close(&pid, handle)?;
        Ok(())
    }

    #[allow(dead_code)]
    fn write_file(&self, path: &str, branch_id: BranchId, data: &str) -> FsResult<()> {
        // M5: Updated to use _in_branch variant
        let path_obj = Path::new(path);
        let resolved = resolve_fskit_path(path_obj);

        let (branch, branch_path) = match resolved {
            ResolvedPath::BranchPath(b, p) => (b, p),
            _ => return Err(agentfs_core::FsError::InvalidArgument),
        };

        // Verify branch matches requested branch
        if branch != branch_id {
            return Err(agentfs_core::FsError::InvalidArgument);
        }

        let opts = OpenOptions {
            read: false,
            write: true,
            create: false,
            truncate: true,
            append: false,
            share: vec![],
            stream: None,
        };
        let pid = agentfs_core::PID::new(0);
        let handle = self.adapter.core().open_in_branch(branch_id, &pid, &branch_path, &opts)?;
        let bytes = data.as_bytes();
        self.adapter.core().write(&pid, handle, 0, bytes)?;
        self.adapter.core().close(&pid, handle)?;
        Ok(())
    }

    #[allow(dead_code)]
    fn read_file(&self, path: &str, branch_id: BranchId) -> FsResult<String> {
        // M5: Updated to use _in_branch variant
        let path_obj = Path::new(path);
        let resolved = resolve_fskit_path(path_obj);

        let (branch, branch_path) = match resolved {
            ResolvedPath::BranchPath(b, p) => (b, p),
            _ => return Err(agentfs_core::FsError::InvalidArgument),
        };

        // Verify branch matches requested branch
        if branch != branch_id {
            return Err(agentfs_core::FsError::InvalidArgument);
        }

        let opts = OpenOptions {
            read: true,
            write: false,
            create: false,
            truncate: false,
            append: false,
            share: vec![],
            stream: None,
        };
        let pid = agentfs_core::PID::new(0);
        let handle = self.adapter.core().open_in_branch(branch_id, &pid, &branch_path, &opts)?;
        let mut buffer = vec![0u8; 1024]; // Simple buffer
        let bytes_read = self.adapter.core().read(&pid, handle, 0, &mut buffer)?;
        self.adapter.core().close(&pid, handle)?;
        Ok(String::from_utf8_lossy(&buffer[..bytes_read]).to_string())
    }
}

/// Main FSKit extension class (simplified for testing)
pub struct AgentFsUnaryExtension {
    adapter: Arc<FsKitAdapter>,
    volume: Option<FsVolume>,
}

impl AgentFsUnaryExtension {
    pub fn new(config: FsKitConfig) -> Result<Self, Box<dyn std::error::Error>> {
        let adapter = Arc::new(FsKitAdapter::new(config)?);

        Ok(Self {
            adapter,
            volume: None,
        })
    }

    /// Load the filesystem resource
    pub fn load_resource(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let volume = FsVolume::new(self.adapter.clone());
        self.volume = Some(volume);
        Ok(())
    }

    /// Unload the filesystem resource
    pub fn unload_resource(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        self.volume = None;
        Ok(())
    }

    /// Get volume for testing
    pub fn volume(&self) -> Option<&FsVolume> {
        self.volume.as_ref()
    }
}

impl FsKitAdapter {
    /// Mount the filesystem using FSKit
    pub fn mount(&self) -> Result<(), Box<dyn std::error::Error>> {
        // In a real macOS implementation, this would register with FSKit
        // For now, this is a placeholder
        tracing::info!(mount_point = %self.config.mount_point, "Mounting AgentFS via FSKit");
        Ok(())
    }

    /// Unmount the filesystem
    pub fn unmount(&self) -> Result<(), Box<dyn std::error::Error>> {
        tracing::info!("Unmounting AgentFS via FSKit");
        Ok(())
    }

    /// Start XPC control service
    pub fn start_xpc_service(&self) -> Result<(), Box<dyn std::error::Error>> {
        // XPC implementation would go here on macOS
        tracing::info!("Starting XPC control service");
        Ok(())
    }
}
