// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS WinFsp Host — Windows filesystem adapter
//!
//! This binary implements a WinFsp host that mounts AgentFS volumes
//! on Windows using the WinFsp user-mode filesystem framework.

#[cfg(target_os = "windows")]
use agentfs_core::{BranchId, FsCore, OpenOptions, ShareMode};
#[cfg(target_os = "windows")]
use agentfs_proto::BranchCreateRequest;
use anyhow::Result;
use clap::Parser;
#[cfg(target_os = "windows")]
use std::collections::HashMap;
#[cfg(target_os = "windows")]
use std::ffi::CStr;
use std::path::PathBuf;
#[cfg(target_os = "windows")]
use std::sync::{Arc, Mutex};

#[cfg(target_os = "windows")]
use winfsp::filesystem::{DirBuffer, FileInfo, VolumeInfo};
#[cfg(target_os = "windows")]
use winfsp::winfsp::{CreateOptions, FileAttributes, SecurityDescriptor};
#[cfg(target_os = "windows")]
use winfsp::{FileSystem, FileSystemHost};

#[derive(Parser)]
struct Args {
    /// Drive letter to mount (e.g., X:)
    mount_point: String,

    /// Configuration file (JSON)
    #[arg(short, long)]
    config: Option<PathBuf>,
}

/// M6: Classifies WinFsp mount paths to support the Branch Directory Architecture.
/// Paths are organized as:
/// - "\" - root directory containing "branches" and ".agentfs"
/// - "\branches" - container for all branches
/// - "\branches\<16-hex>" - root of a specific branch
/// - "\branches\<16-hex>\path\to\file" - files within a branch
/// - "\.agentfs" - control directory
/// - "\.agentfs\control" - control file for management operations
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(target_os = "windows")]
pub enum ResolvedPath {
    /// Root directory "\"
    Root,
    /// The \branches container directory
    BranchesContainer,
    /// Root of a specific branch: \branches\<16-hex>
    BranchRoot(BranchId),
    /// Path within a branch: \branches\<16-hex>\path\to\file
    BranchPath(BranchId, PathBuf),
    /// The \.agentfs control directory
    ControlDir,
    /// The \.agentfs\control file
    ControlFile,
    /// Path does not exist or is invalid
    NotFound,
}

/// File context stored in WinFsp's FileContext pointer
#[derive(Clone)]
#[cfg(target_os = "windows")]
struct FileContext {
    handle_id: agentfs_core::HandleId,
    path: String, // Store path for operations that need it
    branch_id: BranchId,
    pending_delete: bool,
}

/// WinFsp adapter that implements the FSP_FILE_SYSTEM_INTERFACE
#[cfg(target_os = "windows")]
struct AgentFsWinFsp {
    core: Arc<FsCore>,
    volume_label: Mutex<String>,
    #[cfg(target_os = "windows")]
    open_handles: Mutex<HashMap<winfsp::winfsp::FileContext, FileContext>>,
}

/// M6: Resolves a WinFsp path to its classification in the branch directory structure.
///
/// # Path Structure
/// - "\" -> Root
/// - "\branches" -> BranchesContainer
/// - "\branches\<16-hex>" -> BranchRoot(BranchId)
/// - "\branches\<16-hex>\..." -> BranchPath(BranchId, PathBuf)
/// - "\.agentfs" -> ControlDir
/// - "\.agentfs\control" -> ControlFile
/// - Anything else -> NotFound
#[cfg(target_os = "windows")]
fn resolve_winfsp_path(path: &Path) -> ResolvedPath {
    let components: Vec<_> = path.components().collect();

    // Root directory
    if components.is_empty()
        || (components.len() == 1
            && (components[0] == std::path::Component::RootDir
                || matches!(components[0], std::path::Component::Prefix(_))))
    {
        return ResolvedPath::Root;
    }

    // Skip the root/prefix component if present
    let start = if matches!(
        components.first(),
        Some(std::path::Component::RootDir) | Some(std::path::Component::Prefix(_))
    ) {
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

    // Check for \branches
    if first == "branches" {
        if components.len() == start + 1 {
            // Exactly "\branches"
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
            // Exactly "\branches\<id>"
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

    // Check for \.agentfs
    if first == ".agentfs" {
        if components.len() == start + 1 {
            // Exactly "\.agentfs"
            return ResolvedPath::ControlDir;
        }

        let second = match components[start + 1] {
            std::path::Component::Normal(s) => s,
            _ => return ResolvedPath::NotFound,
        };

        if second == "control" && components.len() == start + 2 {
            // Exactly "\.agentfs\control"
            return ResolvedPath::ControlFile;
        }

        return ResolvedPath::NotFound;
    }

    // Unknown path
    ResolvedPath::NotFound
}

#[cfg(target_os = "windows")]
impl AgentFsWinFsp {
    fn new(core: Arc<FsCore>) -> Self {
        Self {
            core,
            volume_label: Mutex::new("AgentFS".to_string()),
            #[cfg(target_os = "windows")]
            open_handles: Mutex::new(HashMap::new()),
        }
    }

    #[cfg(target_os = "windows")]
    fn get_file_context(&self, file_context: winfsp::winfsp::FileContext) -> Option<FileContext> {
        self.open_handles.lock().unwrap().get(&file_context).cloned()
    }

    #[cfg(target_os = "windows")]
    fn set_file_context(&self, file_context: winfsp::winfsp::FileContext, ctx: FileContext) {
        self.open_handles.lock().unwrap().insert(file_context, ctx);
    }

    #[cfg(target_os = "windows")]
    fn remove_file_context(&self, file_context: winfsp::winfsp::FileContext) {
        self.open_handles.lock().unwrap().remove(&file_context);
    }

    /// M6: Gets the client PID for branch-aware operations.
    /// Returns the current process ID as a placeholder.
    #[cfg(target_os = "windows")]
    fn get_client_pid(&self) -> u32 {
        // TODO: Extract actual client PID from WinFsp request context
        // For now, use current process ID
        std::process::id()
    }

    fn convert_path(&self, file_name: &CStr) -> Result<String> {
        let path_str = file_name.to_str()?;
        if path_str.is_empty() {
            Ok("/".to_string())
        } else {
            Ok(format!("/{}", path_str.replace('\\', "/")))
        }
    }

    /// M6: Converts a WinFsp path (CStr) to a PathBuf for resolve_winfsp_path.
    /// Windows paths use backslash as separator.
    #[cfg(target_os = "windows")]
    fn path_from_cstr(&self, file_name: &CStr) -> PathBuf {
        let path_str = file_name.to_str().unwrap_or("");
        if path_str.is_empty() {
            PathBuf::from("\\")
        } else {
            // Ensure path starts with backslash for consistency
            if path_str.starts_with('\\') {
                PathBuf::from(path_str)
            } else {
                PathBuf::from(format!("\\{}", path_str))
            }
        }
    }

    #[cfg(target_os = "windows")]
    fn convert_open_options(
        &self,
        create_options: CreateOptions,
        granted_access: u32,
    ) -> OpenOptions {
        // Map WinFsp access flags to AgentFS options
        let read = (granted_access & winfsp::winfsp::FILE_READ_DATA) != 0;
        let write = (granted_access & winfsp::winfsp::FILE_WRITE_DATA) != 0
            || (granted_access & winfsp::winfsp::FILE_APPEND_DATA) != 0;

        // Map share modes (WinFsp uses inverse logic - 0 means exclusive)
        let share_read = (create_options.share_access & winfsp::winfsp::FILE_SHARE_READ) != 0;
        let share_write = (create_options.share_access & winfsp::winfsp::FILE_SHARE_WRITE) != 0;
        let share_delete = (create_options.share_access & winfsp::winfsp::FILE_SHARE_DELETE) != 0;

        let mut share = Vec::new();
        if share_read {
            share.push(ShareMode::Read);
        }
        if share_write {
            share.push(ShareMode::Write);
        }
        if share_delete {
            share.push(ShareMode::Delete);
        }

        OpenOptions {
            read,
            write,
            create: (create_options.create_options & winfsp::winfsp::FILE_CREATE) != 0
                || (create_options.create_options & winfsp::winfsp::FILE_OPEN_IF) != 0,
            truncate: (create_options.create_options & winfsp::winfsp::FILE_OVERWRITE) != 0
                || (create_options.create_options & winfsp::winfsp::FILE_OVERWRITE_IF) != 0,
            append: (granted_access & winfsp::winfsp::FILE_APPEND_DATA) != 0,
            share,
            stream: None, // Will be set for ADS operations
        }
    }

    #[cfg(target_os = "windows")]
    fn convert_file_info(&self, attrs: &agentfs_core::Attributes) -> FileInfo {
        let mut file_info = FileInfo::default();

        // Set basic attributes
        file_info.file_attributes = if attrs.is_dir {
            FileAttributes::DIRECTORY
        } else {
            FileAttributes::ARCHIVE
        };

        // Set size
        file_info.file_size = attrs.len;

        // Set timestamps (convert from i64 to Windows FILETIME)
        file_info.creation_time = (attrs.times.birthtime as u64 + 116444736000000000) * 10000;
        file_info.last_access_time = (attrs.times.atime as u64 + 116444736000000000) * 10000;
        file_info.last_write_time = (attrs.times.mtime as u64 + 116444736000000000) * 10000;
        file_info.change_time = (attrs.times.ctime as u64 + 116444736000000000) * 10000;

        // Set allocation size (same as file size for simplicity)
        file_info.allocation_size = attrs.len;

        file_info
    }
}

#[cfg(target_os = "windows")]
impl FileSystem for AgentFsWinFsp {
    fn get_volume_info(
        &self,
        _volume_info: &mut VolumeInfo,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let stats = self.core.stats();

        _volume_info.total_size = 1024 * 1024 * 1024; // 1GB for demo
        _volume_info.free_size =
            _volume_info.total_size - (stats.bytes_in_memory + stats.bytes_spilled) as u64;

        // Set volume label
        let label = self.volume_label.lock().unwrap();
        let label_bytes = label.as_bytes();
        let copy_len = std::cmp::min(label_bytes.len(), _volume_info.volume_label.len() - 1);
        _volume_info.volume_label[..copy_len].copy_from_slice(&label_bytes[..copy_len]);
        _volume_info.volume_label[copy_len] = 0;

        Ok(())
    }

    fn set_volume_label(
        &self,
        volume_label: &CStr,
        _volume_info: &mut VolumeInfo,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let label = volume_label.to_str()?.to_string();
        *self.volume_label.lock().unwrap() = label;
        Ok(())
    }

    fn get_security_by_name(
        &self,
        file_name: &CStr,
        _p_file_attributes: Option<&mut FileAttributes>,
        _security_descriptor: Option<&mut SecurityDescriptor>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // M6: Resolve path using branch directory structure
        let path = self.path_from_cstr(file_name);
        let resolved = resolve_winfsp_path(&path);

        match resolved {
            ResolvedPath::Root | ResolvedPath::BranchesContainer | ResolvedPath::ControlDir => {
                // Virtual directories always exist
                if let Some(attrs) = _p_file_attributes {
                    *attrs = FileAttributes::DIRECTORY;
                }
                Ok(())
            }
            ResolvedPath::BranchRoot(_) => {
                // Branch root directories exist if the branch exists
                if let Some(attrs) = _p_file_attributes {
                    *attrs = FileAttributes::DIRECTORY;
                }
                Ok(())
            }
            ResolvedPath::BranchPath(branch_id, ref branch_path) => {
                // Query the actual file in the branch
                let client_pid = self.get_client_pid();
                let _attrs = self.core.getattr_in_branch(branch_id, &client_pid, branch_path)?;
                Ok(())
            }
            ResolvedPath::ControlFile => {
                // Control file exists
                if let Some(attrs) = _p_file_attributes {
                    *attrs = FileAttributes::ARCHIVE;
                }
                Ok(())
            }
            ResolvedPath::NotFound => Err("Path not found".into()),
        }
    }

    fn create(
        &self,
        file_name: &CStr,
        create_options: CreateOptions,
        granted_access: u32,
        _file_attributes: FileAttributes,
        _security_descriptor: Option<&SecurityDescriptor>,
        _allocation_size: u64,
        file_context: &mut winfsp::winfsp::FileContext,
        file_info: &mut FileInfo,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // M6: Resolve path using branch directory structure
        let path = self.path_from_cstr(file_name);
        let resolved = resolve_winfsp_path(&path);

        match resolved {
            ResolvedPath::Root
            | ResolvedPath::BranchesContainer
            | ResolvedPath::BranchRoot(_)
            | ResolvedPath::ControlDir
            | ResolvedPath::ControlFile => {
                // Cannot create virtual directories or control files
                return Err("Cannot create virtual directory or control file".into());
            }
            ResolvedPath::BranchPath(branch_id, ref branch_path) => {
                let client_pid = self.get_client_pid();
                let options = self.convert_open_options(create_options, granted_access);

                // Check if it's a directory creation
                let is_dir =
                    (create_options.create_options & winfsp::winfsp::FILE_DIRECTORY_FILE) != 0;

                let handle_id = if is_dir {
                    // Directory creation within branch
                    self.core.mkdir_in_branch(branch_id, &client_pid, branch_path, 0o755)?;
                    // Open handle for readdir operations
                    self.core.opendir_in_branch(branch_id, &client_pid, branch_path)?
                } else {
                    // File creation within branch
                    self.core.create_in_branch(branch_id, &client_pid, branch_path, &options)?
                };

                // Get attributes for file info
                let attrs = self.core.getattr_in_branch(branch_id, &client_pid, branch_path)?;
                *file_info = self.convert_file_info(&attrs);

                // Store context
                let context = FileContext {
                    handle_id,
                    branch_id,
                    path: file_name.to_str()?.to_string(),
                    pending_delete: false,
                };
                self.set_file_context(*file_context, context);

                Ok(())
            }
            ResolvedPath::NotFound => Err("Invalid path for create operation".into()),
        }
    }

    fn open(
        &self,
        file_name: &CStr,
        create_options: CreateOptions,
        granted_access: u32,
        file_context: &mut winfsp::winfsp::FileContext,
        file_info: &mut FileInfo,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // M6: Resolve path using branch directory structure
        let path = self.path_from_cstr(file_name);
        let resolved = resolve_winfsp_path(&path);

        match resolved {
            ResolvedPath::Root | ResolvedPath::BranchesContainer | ResolvedPath::ControlDir => {
                // Virtual directories - create synthetic directory handle
                // Use a special handle ID (0) to indicate virtual directory
                let context = FileContext {
                    handle_id: agentfs_core::HandleId(0),
                    branch_id: BranchId(ulid::Ulid::nil()),
                    path: file_name.to_str()?.to_string(),
                    pending_delete: false,
                };
                self.set_file_context(*file_context, context);

                // Set directory attributes
                *file_info = FileInfo::default();
                file_info.file_attributes = FileAttributes::DIRECTORY;
                Ok(())
            }
            ResolvedPath::BranchRoot(branch_id) => {
                // Branch root directory - open the root of the branch
                let client_pid = self.get_client_pid();
                let branch_path = std::path::Path::new("/");
                let handle_id = self.core.opendir_in_branch(branch_id, &client_pid, branch_path)?;

                let context = FileContext {
                    handle_id,
                    branch_id,
                    path: file_name.to_str()?.to_string(),
                    pending_delete: false,
                };
                self.set_file_context(*file_context, context);

                // Set directory attributes
                *file_info = FileInfo::default();
                file_info.file_attributes = FileAttributes::DIRECTORY;
                Ok(())
            }
            ResolvedPath::BranchPath(branch_id, ref branch_path) => {
                // Open file or directory within branch
                let client_pid = self.get_client_pid();
                let options = self.convert_open_options(create_options, granted_access);

                let handle_id =
                    self.core.open_in_branch(branch_id, &client_pid, branch_path, &options)?;

                // Get attributes for file info
                let attrs = self.core.getattr_in_branch(branch_id, &client_pid, branch_path)?;
                *file_info = self.convert_file_info(&attrs);

                // Store context
                let context = FileContext {
                    handle_id,
                    branch_id,
                    path: file_name.to_str()?.to_string(),
                    pending_delete: false,
                };
                self.set_file_context(*file_context, context);

                Ok(())
            }
            ResolvedPath::ControlFile => {
                // Control file - create synthetic file handle
                let context = FileContext {
                    handle_id: agentfs_core::HandleId(1), // Special handle for control file
                    branch_id: BranchId(ulid::Ulid::nil()),
                    path: file_name.to_str()?.to_string(),
                    pending_delete: false,
                };
                self.set_file_context(*file_context, context);

                // Set file attributes
                *file_info = FileInfo::default();
                file_info.file_attributes = FileAttributes::ARCHIVE;
                Ok(())
            }
            ResolvedPath::NotFound => Err("Path not found".into()),
        }
    }

    fn overwrite(
        &self,
        file_context: winfsp::winfsp::FileContext,
        _file_attributes: FileAttributes,
        _replace_file_attributes: bool,
        _allocation_size: u64,
        file_info: &mut FileInfo,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let ctx = self.get_file_context(file_context).ok_or("Invalid file context")?;

        // Truncate the file
        self.core.truncate(ctx.handle_id, 0)?;

        // M6: Update file info using stored path and branch context
        let path = self.path_from_cstr(&std::ffi::CString::new(ctx.path.clone())?);
        let resolved = resolve_winfsp_path(&path);

        if let ResolvedPath::BranchPath(branch_id, ref branch_path) = resolved {
            let client_pid = self.get_client_pid();
            let attrs = self.core.getattr_in_branch(branch_id, &client_pid, branch_path)?;
            *file_info = self.convert_file_info(&attrs);
        }

        Ok(())
    }

    fn cleanup(
        &self,
        file_context: winfsp::winfsp::FileContext,
        file_name: Option<&CStr>,
        flags: u32,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut ctx = self.get_file_context(file_context).ok_or("Invalid file context")?;

        // Handle delete-on-close
        if (flags & winfsp::winfsp::FspCleanupDelete) != 0 {
            ctx.pending_delete = true;
            self.set_file_context(file_context, ctx);
        }

        // Handle attribute updates when flags are set
        if let Some(file_name) = file_name {
            let path = self.convert_path(file_name)?;

            // Update timestamps if requested
            if (flags & winfsp::winfsp::FspCleanupSetAllocationSize) != 0
                || (flags & winfsp::winfsp::FspCleanupSetArchive) != 0
                || (flags & winfsp::winfsp::FspCleanupSetLastAccessTime) != 0
                || (flags & winfsp::winfsp::FspCleanupSetLastWriteTime) != 0
                || (flags & winfsp::winfsp::FspCleanupSetChangeTime) != 0
            {
                // For now, just touch the file to update mtime
                let duration =
                    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
                let now = duration.as_secs() as i64;
                let now_nsec = duration.subsec_nanos();
                let times = agentfs_core::FileTimes {
                    atime: now,
                    atime_nsec: now_nsec,
                    mtime: now,
                    mtime_nsec: now_nsec,
                    ctime: now,
                    ctime_nsec: now_nsec,
                    birthtime: now,
                    birthtime_nsec: now_nsec,
                };
                let _ = self.core.set_times(path.as_ref(), times);
            }
        }

        Ok(())
    }

    fn close(
        &self,
        file_context: winfsp::winfsp::FileContext,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(ctx) = self.get_file_context(file_context) {
            // Handle pending delete
            if ctx.pending_delete {
                // TODO: Implement proper delete-on-close path tracking
                // For now, we can't unlink without the path, so this is incomplete
            }

            self.core.close(ctx.handle_id)?;
        }

        self.remove_file_context(file_context);
        Ok(())
    }

    fn read(
        &self,
        file_context: winfsp::winfsp::FileContext,
        buffer: &mut [u8],
        offset: u64,
    ) -> Result<u32, Box<dyn std::error::Error>> {
        let ctx = self.get_file_context(file_context).ok_or("Invalid file context")?;

        let bytes_read = self.core.read(ctx.handle_id, offset, buffer)?;
        Ok(bytes_read as u32)
    }

    fn write(
        &self,
        file_context: winfsp::winfsp::FileContext,
        buffer: &[u8],
        offset: u64,
        _write_to_eof: bool,
        _constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> Result<u32, Box<dyn std::error::Error>> {
        let ctx = self.get_file_context(file_context).ok_or("Invalid file context")?;

        let bytes_written = self.core.write(ctx.handle_id, offset, buffer)?;

        // M6: Update file info using stored path and branch context
        let path = self.path_from_cstr(&std::ffi::CString::new(ctx.path.clone())?);
        let resolved = resolve_winfsp_path(&path);

        if let ResolvedPath::BranchPath(branch_id, ref branch_path) = resolved {
            let client_pid = self.get_client_pid();
            let attrs = self.core.getattr_in_branch(branch_id, &client_pid, branch_path)?;
            *file_info = self.convert_file_info(&attrs);
        }

        Ok(bytes_written as u32)
    }

    fn flush(
        &self,
        file_context: Option<winfsp::winfsp::FileContext>,
        file_info: Option<&mut FileInfo>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(file_context) = file_context {
            if let Some(ctx) = self.get_file_context(file_context) {
                self.core.flush(ctx.handle_id)?;

                if let Some(file_info) = file_info {
                    // TODO: Update file info
                }
            }
        }
        Ok(())
    }

    fn get_file_info(
        &self,
        file_context: winfsp::winfsp::FileContext,
        file_info: &mut FileInfo,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let ctx = self.get_file_context(file_context).ok_or("Invalid file context")?;

        // TODO: Store path in context to get proper attributes
        // For now, return basic file info
        Ok(())
    }

    fn set_basic_info(
        &self,
        file_context: winfsp::winfsp::FileContext,
        _file_attributes: FileAttributes,
        _creation_time: u64,
        _last_access_time: u64,
        _last_write_time: u64,
        _change_time: u64,
        file_info: &mut FileInfo,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let ctx = self.get_file_context(file_context).ok_or("Invalid file context")?;

        // Convert Windows FILETIME to Unix timestamps
        let times = agentfs_core::FileTimes {
            atime: ((_last_access_time / 10000) - 116444736000000000) as i64,
            atime_nsec: 0,
            mtime: ((_last_write_time / 10000) - 116444736000000000) as i64,
            mtime_nsec: 0,
            ctime: ((_change_time / 10000) - 116444736000000000) as i64,
            ctime_nsec: 0,
            birthtime: ((_creation_time / 10000) - 116444736000000000) as i64,
            birthtime_nsec: 0,
        };

        // M6: Set times using stored path and branch context
        let path = self.path_from_cstr(&std::ffi::CString::new(ctx.path.clone())?);
        let resolved = resolve_winfsp_path(&path);

        if let ResolvedPath::BranchPath(branch_id, ref branch_path) = resolved {
            let client_pid = self.get_client_pid();
            self.core.set_times_in_branch(branch_id, &client_pid, branch_path, times)?;

            // Update file info
            let attrs = self.core.getattr_in_branch(branch_id, &client_pid, branch_path)?;
            *file_info = self.convert_file_info(&attrs);
        }

        Ok(())
    }

    fn set_file_size(
        &self,
        file_context: winfsp::winfsp::FileContext,
        new_size: u64,
        _set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let ctx = self.get_file_context(file_context).ok_or("Invalid file context")?;

        self.core.truncate(ctx.handle_id, new_size)?;

        // Update file info
        // TODO: Get path for proper getattr
        Ok(())
    }

    fn can_delete(
        &self,
        file_context: winfsp::winfsp::FileContext,
        file_name: &CStr,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // M6: Resolve path using branch directory structure
        let path = self.path_from_cstr(file_name);
        let resolved = resolve_winfsp_path(&path);

        match resolved {
            ResolvedPath::Root
            | ResolvedPath::BranchesContainer
            | ResolvedPath::BranchRoot(_)
            | ResolvedPath::ControlDir
            | ResolvedPath::ControlFile => {
                // Cannot delete virtual directories or control files
                Err("Cannot delete virtual directory or control file".into())
            }
            ResolvedPath::BranchPath(branch_id, ref branch_path) => {
                // Check if file/directory can be deleted within branch
                let client_pid = self.get_client_pid();
                let attrs = self.core.getattr_in_branch(branch_id, &client_pid, branch_path)?;

                if attrs.is_dir {
                    // For directories, check if empty by opening and reading
                    let handle_id =
                        self.core.opendir_in_branch(branch_id, &client_pid, branch_path)?;
                    let has_entries = self.core.readdir(&client_pid, handle_id)?.is_some();
                    self.core.close(handle_id)?;

                    if has_entries {
                        return Err("Directory not empty".into());
                    }
                }
                Ok(())
            }
            ResolvedPath::NotFound => Err("Path not found".into()),
        }
    }

    fn rename(
        &self,
        file_context: winfsp::winfsp::FileContext,
        file_name: &CStr,
        new_file_name: &CStr,
        _replace_if_exists: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // M6: Resolve paths using branch directory structure
        let old_path = self.path_from_cstr(file_name);
        let new_path = self.path_from_cstr(new_file_name);
        let old_resolved = resolve_winfsp_path(&old_path);
        let new_resolved = resolve_winfsp_path(&new_path);

        match (old_resolved, new_resolved) {
            (
                ResolvedPath::BranchPath(old_branch_id, ref old_branch_path),
                ResolvedPath::BranchPath(new_branch_id, ref new_branch_path),
            ) => {
                // Both paths must be in the same branch
                if old_branch_id != new_branch_id {
                    return Err("Cannot rename across branches".into());
                }

                let client_pid = self.get_client_pid();
                self.core.rename_in_branch(
                    old_branch_id,
                    &client_pid,
                    old_branch_path,
                    new_branch_path,
                    _replace_if_exists,
                )?;
                Ok(())
            }
            _ => Err("Invalid rename operation - can only rename within same branch".into()),
        }
    }

    fn get_security(
        &self,
        file_context: winfsp::winfsp::FileContext,
        _security_descriptor: &mut SecurityDescriptor,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // TODO: Implement security descriptor mapping
        Ok(())
    }

    fn set_security(
        &self,
        file_context: winfsp::winfsp::FileContext,
        _security_descriptor: &SecurityDescriptor,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // TODO: Implement security descriptor setting
        Ok(())
    }

    fn read_directory(
        &self,
        file_context: winfsp::winfsp::FileContext,
        pattern: Option<&CStr>,
        marker: Option<&CStr>,
        buffer: &mut DirBuffer,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let ctx = self.get_file_context(file_context).ok_or("Invalid file context")?;

        // M6: Resolve the directory path to determine what to list
        let path = self.path_from_cstr(&std::ffi::CString::new(ctx.path.clone())?);
        let resolved = resolve_winfsp_path(&path);

        match resolved {
            ResolvedPath::Root => {
                // List virtual directories in root: "branches" and ".agentfs"
                let mut file_info = FileInfo::default();
                file_info.file_attributes = FileAttributes::DIRECTORY;

                buffer.add("branches", &file_info)?;
                buffer.add(".agentfs", &file_info)?;
                Ok(())
            }
            ResolvedPath::BranchesContainer => {
                // List all branches
                let client_pid = self.get_client_pid();
                let branches = self.core.branch_list(&client_pid)?;

                let mut file_info = FileInfo::default();
                file_info.file_attributes = FileAttributes::DIRECTORY;

                for branch_info in branches {
                    let branch_name = format!("{:016x}", branch_info.id.0);
                    buffer.add(&branch_name, &file_info)?;
                }
                Ok(())
            }
            ResolvedPath::ControlDir => {
                // List control file
                let mut file_info = FileInfo::default();
                file_info.file_attributes = FileAttributes::ARCHIVE;
                buffer.add("control", &file_info)?;
                Ok(())
            }
            ResolvedPath::BranchRoot(branch_id) | ResolvedPath::BranchPath(branch_id, _) => {
                // List directory contents within branch
                let client_pid = self.get_client_pid();

                // Read all entries from the directory handle
                loop {
                    match self.core.readdir(&client_pid, ctx.handle_id) {
                        Ok(Some(entry)) => {
                            let mut file_info = FileInfo::default();
                            file_info.file_attributes = if entry.is_dir {
                                FileAttributes::DIRECTORY
                            } else {
                                FileAttributes::ARCHIVE
                            };
                            file_info.file_size = entry.len;

                            buffer.add(&entry.name, &file_info)?;
                        }
                        Ok(None) => break,
                        Err(err) => return Err(Box::new(err)),
                    }
                }
                Ok(())
            }
            ResolvedPath::ControlFile => Err("Cannot read directory on control file".into()),
            ResolvedPath::NotFound => Err("Directory not found".into()),
        }
    }

    fn get_dir_info_by_name(
        &self,
        file_context: winfsp::winfsp::FileContext,
        file_name: &CStr,
        dir_info: &mut FileInfo,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // M6: Resolve path using branch directory structure
        let path = self.path_from_cstr(file_name);
        let resolved = resolve_winfsp_path(&path);

        match resolved {
            ResolvedPath::Root
            | ResolvedPath::BranchesContainer
            | ResolvedPath::ControlDir
            | ResolvedPath::BranchRoot(_) => {
                // Virtual directories
                *dir_info = FileInfo::default();
                dir_info.file_attributes = FileAttributes::DIRECTORY;
                Ok(())
            }
            ResolvedPath::BranchPath(branch_id, ref branch_path) => {
                // Get attributes from branch
                let client_pid = self.get_client_pid();
                let attrs = self.core.getattr_in_branch(branch_id, &client_pid, branch_path)?;
                *dir_info = self.convert_file_info(&attrs);
                Ok(())
            }
            ResolvedPath::ControlFile => {
                // Control file
                *dir_info = FileInfo::default();
                dir_info.file_attributes = FileAttributes::ARCHIVE;
                Ok(())
            }
            ResolvedPath::NotFound => Err("Path not found".into()),
        }
    }

    fn control(
        &self,
        _file_context: winfsp::winfsp::FileContext,
        control_code: u32,
        input_buffer: &[u8],
        output_buffer: &mut [u8],
    ) -> Result<u32, Box<dyn std::error::Error>> {
        // Handle AgentFS control messages via DeviceIoControl
        match control_code {
            // TODO: Define proper IOCTL codes for AgentFS operations
            0x80000001 => {
                // AGENTFS_IOCTL_SNAPSHOT_CREATE (not yet implemented on this platform build)
                // Return zero bytes to indicate unimplemented.
                Ok(0)
            }
            0x80000002 => {
                // AGENTFS_IOCTL_BRANCH_CREATE
                let request: BranchCreateRequest = serde_json::from_slice(input_buffer)?;
                let client_pid = self.get_client_pid();
                let branch_id = self.core.branch_create_from_snapshot(
                    &client_pid,
                    request.from_snapshot,
                    request.name.as_deref(),
                )?;
                let response = agentfs_proto::BranchCreateResponse { branch_id };
                let json = serde_json::to_string(&response)?;
                let bytes = json.as_bytes();
                let copy_len = std::cmp::min(bytes.len(), output_buffer.len());
                output_buffer[..copy_len].copy_from_slice(&bytes[..copy_len]);
                Ok(copy_len as u32)
            }
            0x80000003 => {
                // M6: AGENTFS_IOCTL_BRANCH_BIND is removed - use path-based branching via \branches\<id>\...
                // BranchBind no longer exists in WinFsp mode with branch directories
                Err(
                    "BranchBind is not supported - use path-based access \\branches\\<id>\\..."
                        .into(),
                )
            }
            _ => Err(format!("Unknown control code: {:#x}", control_code).into()),
        }
    }
}

fn main() -> Result<()> {
    #[cfg(not(target_os = "windows"))]
    {
        tracing::info!("AgentFS WinFsp Host - Windows-only binary");
        tracing::info!("This binary requires Windows with WinFsp installed.");
        tracing::info!("On Windows, it would mount AgentFS volumes using the WinFsp framework.");
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        tracing_subscriber::init();

        let args = Args::parse();

        // Create default config
        let config = agentfs_core::FsConfig {
            case_sensitivity: agentfs_core::CaseSensitivity::InsensitivePreserving,
            memory: agentfs_core::MemoryPolicy {
                max_bytes_in_memory: Some(512 * 1024 * 1024), // 512MB
                spill_directory: None,
            },
            limits: agentfs_core::FsLimits {
                max_open_handles: 65536,
                max_branches: 256,
                max_snapshots: 4096,
            },
            cache: agentfs_core::CachePolicy {
                attr_ttl_ms: 1000,
                entry_ttl_ms: 1000,
                negative_ttl_ms: 1000,
                enable_readdir_plus: true,
                auto_cache: true,
                writeback_cache: false,
            },
            enable_xattrs: true,
            enable_ads: true,
            track_events: true,
        };

        let core = Arc::new(FsCore::new(config)?);
        let fs = AgentFsWinFsp::new(core);

        let mut host = FileSystemHost::new()?;
        host.mount(&args.mount_point, fs)?;

        println!("AgentFS mounted on {}", args.mount_point);
        println!("Press Ctrl+C to unmount");

        // Wait for unmount
        host.wait()?;

        Ok(())
    }
}
