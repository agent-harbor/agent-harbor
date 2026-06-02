// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS WinFsp host.
//!
//! This adapter exposes AgentFS branches under `\\branches\\<branch-id>` and a minimal
//! control namespace under `\\.agentfs`.

use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;

#[cfg(target_os = "windows")]
use {
    agentfs_core::{BranchId, FsCore, FsError, HandleId, OpenOptions, PID, ShareMode},
    agentfs_proto::{BranchInfo, Request, Response, SnapshotInfo, validate_request},
    ssz::{Decode, Encode},
    std::{
        ffi::c_void,
        path::{Component, Path},
        sync::{Arc, Mutex},
    },
    tracing::{error, info},
    winfsp::FspError,
    winfsp::{
        Result as WinFspResult, U16CStr,
        constants::FspCleanupFlags,
        filesystem::{
            DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, OpenFileInfo,
            VolumeInfo, WideNameInfo,
        },
        host::{FileSystemHost, VolumeParams},
        winfsp_init,
    },
    winfsp_sys::{FILE_ACCESS_RIGHTS, FILE_FLAGS_AND_ATTRIBUTES},
};

#[cfg(target_os = "windows")]
use windows_sys::Win32::{
    Foundation::{
        STATUS_ACCESS_DENIED, STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_DEVICE_REQUEST,
        STATUS_NOT_A_DIRECTORY, STATUS_NOT_SUPPORTED, STATUS_OBJECT_NAME_COLLISION,
        STATUS_OBJECT_NAME_NOT_FOUND,
    },
    Storage::FileSystem::{
        FILE_APPEND_DATA, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_READ_DATA,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA,
    },
};

#[derive(Parser)]
struct Args {
    /// Drive letter to mount (e.g. X:)
    mount_point: String,
    /// Path to a JSON config file (agentfs_core::FsConfig).
    /// When supplied, fully replaces the auto-derived defaults; the
    /// `--workspace-root` / `--backstore-*` / `--overlay-*` flags
    /// below are ignored.
    #[arg(long)]
    config: Option<PathBuf>,

    /// Workspace root used to derive defaults.  When omitted, the
    /// host walks up from CWD per `specs/Public/Glossary.md`
    /// § "Workspace" — `.ah-workspace` marker → top-most multi-repo
    /// parent → nearest VCS root → CWD.
    #[arg(long)]
    workspace_root: Option<PathBuf>,

    /// Backstore mode.  Default: `hostfs` (writes spill to the
    /// directory passed via `--backstore-root`, enabling the
    /// reflink/block-clone fast path on ReFS).  `in-memory` keeps
    /// upper-layer state in RAM only.
    #[arg(long, value_parser = ["hostfs", "in-memory"])]
    backstore: Option<String>,

    /// Backstore root directory.  Default:
    /// `<workspace-root>/.ah/backstore`.  Created if it does not
    /// exist.  Only meaningful when `--backstore=hostfs`.
    #[arg(long)]
    backstore_root: Option<PathBuf>,

    /// Overlay mode.  Default: `auto` (enabled, lower-root =
    /// workspace).  `disabled` runs FsCore standalone with no
    /// read-through to the host filesystem.
    #[arg(long, value_parser = ["auto", "disabled"])]
    overlay: Option<String>,

    /// Overlay lower-root override.  Default: workspace root.
    /// Only meaningful when overlay is enabled.
    #[arg(long)]
    overlay_lower_root: Option<PathBuf>,

    /// Branch-creation materialization mode — see
    /// `agentfs_core::config::MaterializationMode`.  Default:
    /// `eager` (reflinks the lower tree at branch create time when
    /// the backstore filesystem supports it; falls back to byte-copy
    /// otherwise).  `lazy` skips upfront materialization entirely
    /// (intended for controlled CI environments).
    #[arg(long, value_parser = ["lazy", "eager"])]
    materialization_mode: Option<String>,
}

#[cfg(target_os = "windows")]
// WinFSP requires a control code with custom DeviceType bit 0x8000 set and METHOD_BUFFERED.
// Equivalent to CTL_CODE(0x8000, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS).
const AGENTFS_IOCTL_CMD: u32 = 0x8000_2000;

#[cfg(target_os = "windows")]
#[derive(Debug, Clone, PartialEq, Eq)]
enum ResolvedPath {
    Root,
    BranchesContainer,
    BranchRoot(BranchId),
    BranchPath(BranchId, PathBuf),
    ControlDir,
    ControlFile,
    WorkspacePath(PathBuf),
    NotFound,
}

#[cfg(target_os = "windows")]
#[derive(Debug)]
struct FileContext {
    handle_id: Option<HandleId>,
    path: String,
    is_dir: bool,
    pending_delete: Mutex<bool>,
}

#[cfg(target_os = "windows")]
struct AgentFsWinFsp {
    core: Arc<FsCore>,
    volume_label: Mutex<String>,
}

#[cfg(target_os = "windows")]
fn resolve_winfsp_path(path: &Path) -> ResolvedPath {
    let components: Vec<_> = path.components().collect();

    if components.is_empty()
        || (components.len() == 1
            && (components[0] == Component::RootDir
                || matches!(components[0], Component::Prefix(_))))
    {
        return ResolvedPath::Root;
    }

    let start = if matches!(
        components.first(),
        Some(Component::RootDir) | Some(Component::Prefix(_))
    ) {
        1
    } else {
        0
    };

    if start >= components.len() {
        return ResolvedPath::Root;
    }

    let first = match components[start] {
        Component::Normal(s) => s,
        _ => return ResolvedPath::NotFound,
    };

    if first == "branches" {
        if components.len() == start + 1 {
            return ResolvedPath::BranchesContainer;
        }

        let branch_str = match components[start + 1] {
            Component::Normal(s) => s,
            _ => return ResolvedPath::NotFound,
        };

        let branch_str = match branch_str.to_str() {
            Some(s) => s,
            None => return ResolvedPath::NotFound,
        };

        let branch_id = match branch_str.parse::<BranchId>() {
            Ok(id) => id,
            Err(_) => return ResolvedPath::NotFound,
        };

        if components.len() == start + 2 {
            return ResolvedPath::BranchRoot(branch_id);
        }

        let mut branch_path = PathBuf::from("/");
        for component in &components[(start + 2)..] {
            if let Component::Normal(s) = component {
                branch_path.push(s);
            } else {
                return ResolvedPath::NotFound;
            }
        }

        return ResolvedPath::BranchPath(branch_id, branch_path);
    }

    if first == ".agentfs" {
        if components.len() == start + 1 {
            return ResolvedPath::ControlDir;
        }

        let second = match components[start + 1] {
            Component::Normal(s) => s,
            _ => return ResolvedPath::NotFound,
        };

        if second == "control" && components.len() == start + 2 {
            return ResolvedPath::ControlFile;
        }

        return ResolvedPath::NotFound;
    }

    // Paths outside branches/ and .agentfs/ live in the default workspace.
    let mut ws_path = PathBuf::from("/");
    for component in &components[start..] {
        if let Component::Normal(s) = component {
            ws_path.push(s);
        } else {
            return ResolvedPath::NotFound;
        }
    }
    ResolvedPath::WorkspacePath(ws_path)
}

#[cfg(target_os = "windows")]
impl AgentFsWinFsp {
    fn new(core: Arc<FsCore>) -> Self {
        Self {
            core,
            volume_label: Mutex::new("AgentHarborFS".to_string()),
        }
    }

    fn now_filetime(ts_sec: i64, ts_nsec: u32) -> u64 {
        // Unix epoch to FILETIME epoch offset in 100ns ticks.
        const EPOCH_DIFF_100NS: u64 = 11644473600_u64 * 10_000_000;
        if ts_sec <= 0 {
            return EPOCH_DIFF_100NS;
        }
        EPOCH_DIFF_100NS
            .saturating_add((ts_sec as u64).saturating_mul(10_000_000))
            .saturating_add((ts_nsec as u64) / 100)
    }

    fn to_virtual_path(file_name: &U16CStr) -> PathBuf {
        let mut path = file_name.to_string_lossy();
        if path.is_empty() {
            path.push('\\');
        }
        if !path.starts_with('\\') {
            path.insert(0, '\\');
        }
        PathBuf::from(path)
    }

    fn get_client_pid(&self) -> PID {
        let pid = std::process::id();
        self.core.register_process_identity_simple(pid, 0, 0)
    }

    fn convert_open_options(
        &self,
        _create_options: u32,
        granted_access: FILE_ACCESS_RIGHTS,
    ) -> OpenOptions {
        let granted = granted_access as u32;
        let share_read = (granted & FILE_SHARE_READ) != 0;
        let share_write = (granted & FILE_SHARE_WRITE) != 0;
        let share_delete = (granted & FILE_SHARE_DELETE) != 0;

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
            read: (granted & FILE_READ_DATA) != 0,
            write: (granted & FILE_WRITE_DATA) != 0 || (granted & FILE_APPEND_DATA) != 0,
            create: true,
            truncate: false,
            append: (granted & FILE_APPEND_DATA) != 0,
            share,
            stream: None,
        }
    }

    fn convert_file_info(&self, attrs: &agentfs_core::Attributes) -> FileInfo {
        let mut info = FileInfo::default();
        info.file_attributes = if attrs.is_dir {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_ARCHIVE
        };
        info.allocation_size = attrs.len;
        info.file_size = attrs.len;
        info.creation_time = Self::now_filetime(attrs.times.birthtime, attrs.times.birthtime_nsec);
        info.last_access_time = Self::now_filetime(attrs.times.atime, attrs.times.atime_nsec);
        info.last_write_time = Self::now_filetime(attrs.times.mtime, attrs.times.mtime_nsec);
        info.change_time = Self::now_filetime(attrs.times.ctime, attrs.times.ctime_nsec);
        info.index_number = 0;
        info.hard_links = attrs.nlink;
        info.ea_size = 0;
        info
    }

    fn fs_not_found<T>() -> WinFspResult<T> {
        Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))
    }

    fn map_fs_error(err: agentfs_core::FsError) -> FspError {
        use agentfs_core::FsError;
        match err {
            FsError::NotFound => FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND),
            FsError::AlreadyExists => FspError::NTSTATUS(STATUS_OBJECT_NAME_COLLISION),
            FsError::NotADirectory => FspError::NTSTATUS(STATUS_NOT_A_DIRECTORY),
            FsError::AccessDenied => FspError::NTSTATUS(STATUS_ACCESS_DENIED),
            _ => FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST),
        }
    }

    fn fs_error_to_errno(err: &FsError) -> u32 {
        match err {
            FsError::NotFound => 2,              // ENOENT
            FsError::AlreadyExists => 17,        // EEXIST
            FsError::AccessDenied => 13,         // EACCES
            FsError::OperationNotPermitted => 1, // EPERM
            FsError::InvalidArgument => 22,      // EINVAL
            FsError::Busy => 16,                 // EBUSY
            _ => 5,                              // EIO
        }
    }

    fn extract_framed_payload(data: &[u8]) -> Result<&[u8], FspError> {
        if data.len() < 4 {
            return Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST));
        }
        let mut len_bytes = [0u8; 4];
        len_bytes.copy_from_slice(&data[..4]);
        let payload_len = u32::from_le_bytes(len_bytes) as usize;
        let end = 4 + payload_len;
        if payload_len == 0 || end > data.len() {
            return Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST));
        }
        Ok(&data[4..end])
    }

    fn frame_response_bytes(mut payload: Vec<u8>) -> Vec<u8> {
        let mut framed = Vec::with_capacity(payload.len() + 4);
        framed.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        framed.append(&mut payload);
        framed
    }

    fn handle_control_request(&self, input: &[u8]) -> WinFspResult<Vec<u8>> {
        let payload = Self::extract_framed_payload(input)?;
        let request = Request::from_ssz_bytes(payload)
            .map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;

        if let Err(err) = validate_request(&request) {
            let response = Response::error(err.to_string(), Some(22));
            return Ok(Self::frame_response_bytes(response.as_ssz_bytes()));
        }

        match request {
            Request::SnapshotCreate((_, req)) => {
                let name = req.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
                match self.core.snapshot_create(name.as_deref()) {
                    Ok(snapshot_id) => {
                        let snapshots = self.core.snapshot_list();
                        let name = snapshots
                            .iter()
                            .find(|(id, _)| *id == snapshot_id)
                            .and_then(|(_, snapshot_name)| snapshot_name.clone());
                        let response = Response::snapshot_create(SnapshotInfo {
                            id: snapshot_id.to_string().into_bytes(),
                            name: name.map(|n| n.into_bytes()),
                        });
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                    Err(err) => {
                        let response = Response::error(
                            format!("{:?}", err),
                            Some(Self::fs_error_to_errno(&err)),
                        );
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                }
            }
            Request::SnapshotList(_) => {
                let snapshots = self.core.snapshot_list();
                let infos: Vec<SnapshotInfo> = snapshots
                    .into_iter()
                    .map(|(id, name)| SnapshotInfo {
                        id: id.to_string().into_bytes(),
                        name: name.map(|n| n.into_bytes()),
                    })
                    .collect();
                let response = Response::snapshot_list(infos);
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
            Request::BranchCreate((_, req)) => {
                let from = String::from_utf8_lossy(&req.from);
                let snapshot_id =
                    from.parse().map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                let name = req.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
                match self.core.branch_create_from_snapshot(snapshot_id, name.as_deref()) {
                    Ok(branch_id) => {
                        let branches = self.core.branch_list();
                        let branch = branches
                            .iter()
                            .find(|b| b.id == branch_id)
                            .ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                        let response = Response::branch_create(BranchInfo {
                            id: branch.id.to_string().into_bytes(),
                            name: branch.name.clone().map(|n| n.into_bytes()),
                            parent: branch
                                .parent
                                .map(|p| p.to_string())
                                .unwrap_or_default()
                                .into_bytes(),
                        });
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                    Err(err) => {
                        let response = Response::error(
                            format!("{:?}", err),
                            Some(Self::fs_error_to_errno(&err)),
                        );
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                }
            }
            Request::BranchDelete((_, req)) => {
                let branch = String::from_utf8_lossy(&req.branch);
                let branch_id = branch
                    .parse::<BranchId>()
                    .map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                match self.core.branch_delete(branch_id, req.force) {
                    Ok(bytes_reclaimed) => {
                        let response = Response::branch_delete(req.branch, bytes_reclaimed);
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                    Err(err) => {
                        let response = Response::error(
                            format!("{:?}", err),
                            Some(Self::fs_error_to_errno(&err)),
                        );
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                }
            }
            Request::BranchList(_) => {
                let branches = self.core.branch_list();
                let infos: Vec<BranchInfo> = branches
                    .into_iter()
                    .map(|branch| BranchInfo {
                        id: branch.id.to_string().into_bytes(),
                        name: branch.name.map(|n| n.into_bytes()),
                        parent: branch
                            .parent
                            .map(|p| p.to_string())
                            .unwrap_or_default()
                            .into_bytes(),
                    })
                    .collect();
                let response = Response::branch_list(infos);
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
            Request::BranchBind((_, _)) | Request::BranchUnbind((_, _)) => {
                let response = Response::error(
                    "Branch bind operations are not supported in WinFSP path mode".to_string(),
                    Some(95),
                );
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
            _ => {
                let response = Response::error("Unsupported operation".to_string(), Some(95));
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
        }
    }

    fn list_virtual_root(&self, marker: &DirMarker, buffer: &mut [u8]) -> WinFspResult<u32> {
        let mut cursor = 0;
        // Fixed virtual entries in sorted order.  When `marker` contains a
        // name, skip all entries up to and including it (WinFSP resumes
        // *after* the marker).
        let virtual_entries: &[&str] = &[".agentfs", "branches"];
        let start = Self::skip_past_marker(virtual_entries, marker);

        for &name in &virtual_entries[start..] {
            let mut entry = DirInfo::<255>::new();
            entry.set_name(name)?;
            entry.file_info_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
            if !entry.append_to_buffer(buffer, &mut cursor) {
                return Ok(cursor);
            }
        }

        // Also enumerate workspace root entries from FsCore.
        let marker_str = marker.inner_as_cstr().map(|m| m.to_string_lossy());
        let pid = self.get_client_pid();
        if let Ok(dir_handle) = self.core.opendir(&pid, Path::new("/")) {
            loop {
                match self.core.readdir(&pid, dir_handle) {
                    Ok(Some(ws_entry)) => {
                        // Skip entries that duplicate virtual names.
                        if ws_entry.name == ".agentfs" || ws_entry.name == "branches" {
                            continue;
                        }
                        // Respect the marker: skip entries <= marker.
                        if let Some(ref m) = marker_str {
                            if ws_entry.name.as_str() <= m.as_ref() as &str {
                                continue;
                            }
                        }
                        let mut entry = DirInfo::<255>::new();
                        if entry.set_name(&ws_entry.name).is_err() {
                            continue;
                        }
                        let f = entry.file_info_mut();
                        f.file_attributes = if ws_entry.is_dir {
                            FILE_ATTRIBUTE_DIRECTORY
                        } else {
                            FILE_ATTRIBUTE_ARCHIVE
                        };
                        f.file_size = ws_entry.len;
                        f.allocation_size = ws_entry.len;
                        if !entry.append_to_buffer(buffer, &mut cursor) {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
            let _ = self.core.close(&pid, dir_handle);
        }

        let _ = DirInfo::<255>::finalize_buffer(buffer, &mut cursor);
        Ok(cursor)
    }

    fn list_branches(&self, marker: &DirMarker, buffer: &mut [u8]) -> WinFspResult<u32> {
        let mut cursor = 0;
        let branches = self.core.branch_list();
        let marker_str = marker.inner_as_cstr().map(|m| m.to_string_lossy());

        let mut past_marker = marker.is_none();
        for branch in branches {
            let name = format!("{:016x}", branch.id.0);
            if !past_marker {
                if marker_str.as_deref() == Some(&name) {
                    past_marker = true;
                }
                continue;
            }
            let mut entry = DirInfo::<255>::new();
            entry.set_name(name)?;
            entry.file_info_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
            if !entry.append_to_buffer(buffer, &mut cursor) {
                break;
            }
        }

        let _ = DirInfo::<255>::finalize_buffer(buffer, &mut cursor);
        Ok(cursor)
    }

    fn list_control_dir(&self, marker: &DirMarker, buffer: &mut [u8]) -> WinFspResult<u32> {
        let mut cursor = 0;
        // Only one entry: "control".  If the marker already points at it,
        // we have exhausted the directory.
        if marker.is_none() {
            let mut control = DirInfo::<255>::new();
            control.set_name("control")?;
            control.file_info_mut().file_attributes = FILE_ATTRIBUTE_ARCHIVE;
            let _ = control.append_to_buffer(buffer, &mut cursor);
        }
        let _ = DirInfo::<255>::finalize_buffer(buffer, &mut cursor);
        Ok(cursor)
    }

    /// Given a sorted list of entry names and a DirMarker, return the index
    /// of the first entry *after* the marker.  Entries whose name is
    /// lexicographically <= the marker are skipped.  This handles both exact
    /// matches and markers that refer to entries outside the virtual list
    /// (e.g. workspace files that sort after "branches").
    fn skip_past_marker(entries: &[&str], marker: &DirMarker) -> usize {
        let name = match marker.inner_as_cstr() {
            Some(m) => m.to_string_lossy(),
            None => return 0,
        };
        let mut start = 0;
        for (i, entry) in entries.iter().enumerate() {
            if *entry <= &*name {
                start = i + 1;
            }
        }
        start
    }

    fn list_branch_path(
        &self,
        handle: HandleId,
        marker: &DirMarker,
        buffer: &mut [u8],
    ) -> WinFspResult<u32> {
        let mut cursor = 0;
        let pid = self.get_client_pid();
        let marker_str = marker.inner_as_cstr().map(|m| m.to_string_lossy());

        loop {
            match self.core.readdir(&pid, handle).map_err(Self::map_fs_error)? {
                Some(entry) => {
                    // Skip entries up to and including the marker so WinFSP
                    // resumes after the last entry it already returned.
                    if let Some(ref m) = marker_str {
                        if entry.name.as_str() <= m.as_ref() as &str {
                            continue;
                        }
                    }
                    let mut dir_info = DirInfo::<255>::new();
                    dir_info.set_name(entry.name)?;
                    let f = dir_info.file_info_mut();
                    f.file_attributes = if entry.is_dir {
                        FILE_ATTRIBUTE_DIRECTORY
                    } else {
                        FILE_ATTRIBUTE_ARCHIVE
                    };
                    f.file_size = entry.len;
                    f.allocation_size = entry.len;
                    if !dir_info.append_to_buffer(buffer, &mut cursor) {
                        break;
                    }
                }
                None => break,
            }
        }

        let _ = DirInfo::<255>::finalize_buffer(buffer, &mut cursor);
        Ok(cursor)
    }
}

#[cfg(target_os = "windows")]
impl FileSystemContext for AgentFsWinFsp {
    type FileContext = FileContext;

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        _security_descriptor: Option<&mut [c_void]>,
        _reparse_point_resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> WinFspResult<FileSecurity> {
        let path = Self::to_virtual_path(file_name);
        match resolve_winfsp_path(&path) {
            ResolvedPath::Root | ResolvedPath::BranchesContainer | ResolvedPath::ControlDir => {
                Ok(FileSecurity {
                    reparse: false,
                    sz_security_descriptor: 0,
                    attributes: FILE_ATTRIBUTE_DIRECTORY,
                })
            }
            ResolvedPath::BranchRoot(_) => Ok(FileSecurity {
                reparse: false,
                sz_security_descriptor: 0,
                attributes: FILE_ATTRIBUTE_DIRECTORY,
            }),
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(AgentFsWinFsp::map_fs_error)?;
                Ok(FileSecurity {
                    reparse: false,
                    sz_security_descriptor: 0,
                    attributes: if attrs.is_dir {
                        FILE_ATTRIBUTE_DIRECTORY
                    } else {
                        FILE_ATTRIBUTE_ARCHIVE
                    },
                })
            }
            ResolvedPath::ControlFile => Ok(FileSecurity {
                reparse: false,
                sz_security_descriptor: 0,
                attributes: FILE_ATTRIBUTE_ARCHIVE,
            }),
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?;
                Ok(FileSecurity {
                    reparse: false,
                    sz_security_descriptor: 0,
                    attributes: if attrs.is_dir {
                        FILE_ATTRIBUTE_DIRECTORY
                    } else {
                        FILE_ATTRIBUTE_ARCHIVE
                    },
                })
            }
            ResolvedPath::NotFound => Self::fs_not_found(),
        }
    }

    fn open(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        granted_access: FILE_ACCESS_RIGHTS,
        file_info: &mut OpenFileInfo,
    ) -> WinFspResult<Self::FileContext> {
        let path = Self::to_virtual_path(file_name);
        match resolve_winfsp_path(&path) {
            ResolvedPath::Root | ResolvedPath::BranchesContainer | ResolvedPath::ControlDir => {
                file_info.as_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                Ok(FileContext {
                    handle_id: None,
                    path: file_name.to_string_lossy(),
                    is_dir: true,
                    pending_delete: Mutex::new(false),
                })
            }
            ResolvedPath::BranchRoot(branch_id) => {
                let pid = self.get_client_pid();
                let handle_id = self
                    .core
                    .opendir_in_branch(branch_id, &pid, Path::new("/"))
                    .map_err(AgentFsWinFsp::map_fs_error)?;

                file_info.as_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: true,
                    pending_delete: Mutex::new(false),
                })
            }
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(AgentFsWinFsp::map_fs_error)?;
                *file_info.as_mut() = self.convert_file_info(&attrs);

                let handle_id = if attrs.is_dir {
                    self.core
                        .opendir_in_branch(branch_id, &pid, &branch_path)
                        .map_err(AgentFsWinFsp::map_fs_error)?
                } else {
                    let opts = self.convert_open_options(create_options, granted_access);
                    self.core
                        .open_in_branch(branch_id, &pid, &branch_path, &opts)
                        .map_err(AgentFsWinFsp::map_fs_error)?
                };

                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: attrs.is_dir,
                    pending_delete: Mutex::new(false),
                })
            }
            ResolvedPath::ControlFile => {
                info!(path = %file_name.to_string_lossy(), "opening control file");
                file_info.as_mut().file_attributes = FILE_ATTRIBUTE_ARCHIVE;
                Ok(FileContext {
                    handle_id: None,
                    path: file_name.to_string_lossy(),
                    is_dir: false,
                    pending_delete: Mutex::new(false),
                })
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?;
                *file_info.as_mut() = self.convert_file_info(&attrs);

                let handle_id = if attrs.is_dir {
                    self.core.opendir(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?
                } else {
                    let opts = self.convert_open_options(create_options, granted_access);
                    self.core.open(&pid, &ws_path, &opts).map_err(AgentFsWinFsp::map_fs_error)?
                };

                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: attrs.is_dir,
                    pending_delete: Mutex::new(false),
                })
            }
            ResolvedPath::NotFound => Self::fs_not_found(),
        }
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        granted_access: FILE_ACCESS_RIGHTS,
        file_attributes: FILE_FLAGS_AND_ATTRIBUTES,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut OpenFileInfo,
    ) -> WinFspResult<Self::FileContext> {
        let path = Self::to_virtual_path(file_name);
        let resolved = resolve_winfsp_path(&path);
        let is_dir_create = (file_attributes as u32 & FILE_ATTRIBUTE_DIRECTORY) != 0;

        match resolved {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let handle_id = if is_dir_create {
                    self.core
                        .mkdir_in_branch(branch_id, &pid, &branch_path, 0o755)
                        .map_err(AgentFsWinFsp::map_fs_error)?;
                    self.core
                        .opendir_in_branch(branch_id, &pid, &branch_path)
                        .map_err(AgentFsWinFsp::map_fs_error)?
                } else {
                    let mut opts = self.convert_open_options(create_options, granted_access);
                    opts.create = true;
                    self.core
                        .create_in_branch(branch_id, &pid, &branch_path, &opts)
                        .map_err(AgentFsWinFsp::map_fs_error)?
                };

                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(AgentFsWinFsp::map_fs_error)?;
                *file_info.as_mut() = self.convert_file_info(&attrs);

                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: attrs.is_dir,
                    pending_delete: Mutex::new(false),
                })
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let handle_id = if is_dir_create {
                    self.core.mkdir(&pid, &ws_path, 0o755).map_err(AgentFsWinFsp::map_fs_error)?;
                    self.core.opendir(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?
                } else {
                    let mut opts = self.convert_open_options(create_options, granted_access);
                    opts.create = true;
                    self.core.create(&pid, &ws_path, &opts).map_err(AgentFsWinFsp::map_fs_error)?
                };

                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?;
                *file_info.as_mut() = self.convert_file_info(&attrs);

                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: attrs.is_dir,
                    pending_delete: Mutex::new(false),
                })
            }
            _ => Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED)),
        }
    }

    fn cleanup(&self, context: &Self::FileContext, _file_name: Option<&U16CStr>, flags: u32) {
        if FspCleanupFlags::FspCleanupDelete.is_flagged(flags) {
            if let Ok(mut pending) = context.pending_delete.lock() {
                *pending = true;
            }
        }
    }

    fn close(&self, context: Self::FileContext) {
        if let Some(handle_id) = context.handle_id {
            let pid = self.get_client_pid();
            if let Err(err) = self.core.close(&pid, handle_id) {
                error!(?err, "failed to close handle");
            }
        }

        let pending_delete = context.pending_delete.lock().map(|p| *p).unwrap_or(false);
        if !pending_delete {
            return;
        }

        let virtual_path = PathBuf::from(if context.path.starts_with('\\') {
            context.path
        } else {
            format!("\\{}", context.path)
        });

        match resolve_winfsp_path(&virtual_path) {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let result = if context.is_dir {
                    self.core.rmdir_in_branch(branch_id, &pid, &branch_path)
                } else {
                    self.core.unlink_in_branch(branch_id, &pid, &branch_path)
                };
                if let Err(err) = result {
                    error!(?err, "delete-on-close failed");
                }
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let result = if context.is_dir {
                    self.core.rmdir(&pid, &ws_path)
                } else {
                    self.core.unlink(&pid, &ws_path)
                };
                if let Err(err) = result {
                    error!(?err, "delete-on-close failed");
                }
            }
            _ => {}
        }
    }

    fn flush(
        &self,
        context: Option<&Self::FileContext>,
        file_info: &mut FileInfo,
    ) -> WinFspResult<()> {
        if let Some(ctx) = context {
            if ctx.handle_id.is_some() {
                self.get_file_info(ctx, file_info)?;
            }
        }
        Ok(())
    }

    fn get_file_info(
        &self,
        context: &Self::FileContext,
        file_info: &mut FileInfo,
    ) -> WinFspResult<()> {
        let virtual_path = PathBuf::from(if context.path.starts_with('\\') {
            context.path.clone()
        } else {
            format!("\\{}", context.path)
        });

        match resolve_winfsp_path(&virtual_path) {
            ResolvedPath::Root | ResolvedPath::BranchesContainer | ResolvedPath::ControlDir => {
                file_info.file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                file_info.file_size = 0;
                file_info.allocation_size = 0;
                Ok(())
            }
            ResolvedPath::ControlFile => {
                file_info.file_attributes = FILE_ATTRIBUTE_ARCHIVE;
                file_info.file_size = 0;
                file_info.allocation_size = 0;
                Ok(())
            }
            ResolvedPath::BranchRoot(_) => {
                file_info.file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                file_info.file_size = 0;
                file_info.allocation_size = 0;
                Ok(())
            }
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(AgentFsWinFsp::map_fs_error)?;
                *file_info = self.convert_file_info(&attrs);
                Ok(())
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?;
                *file_info = self.convert_file_info(&attrs);
                Ok(())
            }
            ResolvedPath::NotFound => Self::fs_not_found(),
        }
    }

    fn read(
        &self,
        context: &Self::FileContext,
        buffer: &mut [u8],
        offset: u64,
    ) -> WinFspResult<u32> {
        let handle = context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        let pid = self.get_client_pid();
        let read = self
            .core
            .read(&pid, handle, offset, buffer)
            .map_err(AgentFsWinFsp::map_fs_error)?;
        Ok(read as u32)
    }

    fn write(
        &self,
        context: &Self::FileContext,
        buffer: &[u8],
        offset: u64,
        _write_to_eof: bool,
        _constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> WinFspResult<u32> {
        let handle = context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        let pid = self.get_client_pid();
        let wrote = self
            .core
            .write(&pid, handle, offset, buffer)
            .map_err(AgentFsWinFsp::map_fs_error)?;
        self.get_file_info(context, file_info)?;
        Ok(wrote as u32)
    }

    fn read_directory(
        &self,
        context: &Self::FileContext,
        _pattern: Option<&U16CStr>,
        marker: DirMarker,
        buffer: &mut [u8],
    ) -> WinFspResult<u32> {
        let virtual_path = PathBuf::from(if context.path.starts_with('\\') {
            context.path.clone()
        } else {
            format!("\\{}", context.path)
        });

        match resolve_winfsp_path(&virtual_path) {
            ResolvedPath::Root => self.list_virtual_root(&marker, buffer),
            ResolvedPath::BranchesContainer => self.list_branches(&marker, buffer),
            ResolvedPath::ControlDir => self.list_control_dir(&marker, buffer),
            ResolvedPath::BranchRoot(_) | ResolvedPath::BranchPath(_, _) => {
                let handle =
                    context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                self.list_branch_path(handle, &marker, buffer)
            }
            ResolvedPath::WorkspacePath(_) => {
                let handle =
                    context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                self.list_branch_path(handle, &marker, buffer)
            }
            _ => Err(FspError::NTSTATUS(STATUS_NOT_A_DIRECTORY)),
        }
    }

    fn set_delete(
        &self,
        context: &Self::FileContext,
        _file_name: &U16CStr,
        delete_file: bool,
    ) -> WinFspResult<()> {
        let mut pending = context
            .pending_delete
            .lock()
            .map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        *pending = delete_file;
        Ok(())
    }

    fn set_file_size(
        &self,
        context: &Self::FileContext,
        new_size: u64,
        _set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> WinFspResult<()> {
        let handle = context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        let pid = self.get_client_pid();
        self.core
            .ftruncate(&pid, handle, new_size)
            .map_err(AgentFsWinFsp::map_fs_error)?;
        self.get_file_info(context, file_info)
    }

    fn rename(
        &self,
        _context: &Self::FileContext,
        file_name: &U16CStr,
        new_file_name: &U16CStr,
        _replace_if_exists: bool,
    ) -> WinFspResult<()> {
        let old_path = Self::to_virtual_path(file_name);
        let new_path = Self::to_virtual_path(new_file_name);

        match (
            resolve_winfsp_path(&old_path),
            resolve_winfsp_path(&new_path),
        ) {
            (
                ResolvedPath::BranchPath(old_branch, old_rel),
                ResolvedPath::BranchPath(new_branch, new_rel),
            ) if old_branch == new_branch => {
                let pid = self.get_client_pid();
                self.core
                    .rename_in_branch(old_branch, &pid, &old_rel, &new_rel)
                    .map_err(AgentFsWinFsp::map_fs_error)
            }
            (ResolvedPath::WorkspacePath(old_ws), ResolvedPath::WorkspacePath(new_ws)) => {
                let pid = self.get_client_pid();
                self.core.rename(&pid, &old_ws, &new_ws).map_err(AgentFsWinFsp::map_fs_error)
            }
            _ => Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED)),
        }
    }

    fn get_dir_info_by_name(
        &self,
        _context: &Self::FileContext,
        file_name: &U16CStr,
        out_dir_info: &mut DirInfo,
    ) -> WinFspResult<()> {
        let path = Self::to_virtual_path(file_name);
        match resolve_winfsp_path(&path) {
            ResolvedPath::Root
            | ResolvedPath::BranchesContainer
            | ResolvedPath::ControlDir
            | ResolvedPath::BranchRoot(_) => {
                out_dir_info.file_info_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                Ok(())
            }
            ResolvedPath::ControlFile => {
                out_dir_info.file_info_mut().file_attributes = FILE_ATTRIBUTE_ARCHIVE;
                Ok(())
            }
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(AgentFsWinFsp::map_fs_error)?;
                *out_dir_info.file_info_mut() = self.convert_file_info(&attrs);
                Ok(())
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentFsWinFsp::map_fs_error)?;
                *out_dir_info.file_info_mut() = self.convert_file_info(&attrs);
                Ok(())
            }
            ResolvedPath::NotFound => Self::fs_not_found(),
        }
    }

    fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> WinFspResult<()> {
        let stats = self.core.stats();
        out_volume_info.total_size = 1024 * 1024 * 1024;
        out_volume_info.free_size = out_volume_info
            .total_size
            .saturating_sub((stats.bytes_in_memory + stats.bytes_spilled) as u64);

        let label = self
            .volume_label
            .lock()
            .map(|l| l.clone())
            .unwrap_or_else(|_| "AgentHarborFS".to_string());
        out_volume_info.set_volume_label(label);
        Ok(())
    }

    fn set_volume_label(
        &self,
        volume_label: &U16CStr,
        volume_info: &mut VolumeInfo,
    ) -> WinFspResult<()> {
        let label = volume_label.to_string_lossy();
        if let Ok(mut existing) = self.volume_label.lock() {
            *existing = label.clone();
        }
        volume_info.set_volume_label(label);
        Ok(())
    }

    fn control(
        &self,
        context: &Self::FileContext,
        control_code: u32,
        input: &[u8],
        output: &mut [u8],
    ) -> WinFspResult<u32> {
        // Route control requests by handle identity instead of path text.
        // For the control pseudo-file we always create a non-directory context
        // with no backing core handle.
        let is_control_handle = context.handle_id.is_none() && !context.is_dir;
        info!(
            path = %context.path,
            code = control_code,
            input_len = input.len(),
            output_len = output.len(),
            is_control_handle,
            "control request"
        );

        if !is_control_handle {
            return Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST));
        }

        if control_code != AGENTFS_IOCTL_CMD {
            info!(
                code = control_code,
                expected = AGENTFS_IOCTL_CMD,
                "unexpected control code"
            );
            return Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST));
        }

        let response = self.handle_control_request(input)?;
        if response.len() > output.len() {
            return Err(FspError::NTSTATUS(STATUS_BUFFER_TOO_SMALL));
        }
        output[..response.len()].copy_from_slice(&response);
        Ok(response.len() as u32)
    }

    fn get_security(
        &self,
        _context: &Self::FileContext,
        _security_descriptor: Option<&mut [c_void]>,
    ) -> WinFspResult<u64> {
        Ok(0)
    }

    fn set_security(
        &self,
        _context: &Self::FileContext,
        _security_information: u32,
        _modification_descriptor: winfsp::filesystem::ModificationDescriptor,
    ) -> WinFspResult<()> {
        Err(FspError::NTSTATUS(STATUS_NOT_SUPPORTED))
    }
}

/// Build the FsConfig from CLI args when no `--config` JSON is
/// supplied.  Starts from `FsConfig::for_workspace(workspace)` (the
/// HostFs + overlay + Eager-with-reflink default — see
/// `specs/Public/Configuration.md` § "[agentfs]") and overrides the
/// fields the user passed explicitly.  Also applies the
/// WinFsp-host-specific Windows tweaks (case-insensitive preserving,
/// 512 MiB in-memory cap, larger handle/branch/snapshot limits,
/// 1 s attribute/entry TTL, passthrough enabled, ADS on).
#[cfg(target_os = "windows")]
fn build_config_from_cli(args: &Args) -> Result<agentfs_core::FsConfig> {
    let workspace = match args.workspace_root.clone() {
        Some(p) => p,
        None => agentfs_core::workspace::detect_workspace_root(&std::env::current_dir()?)
            .ok_or_else(|| anyhow::anyhow!("cannot canonicalize CWD for workspace detection"))?,
    };

    let mut config = agentfs_core::FsConfig::for_workspace(&workspace);

    // Apply --backstore / --backstore-root overrides.
    let backstore_mode = args.backstore.as_deref().unwrap_or("hostfs");
    match backstore_mode {
        "in-memory" => {
            config.backstore = agentfs_core::BackstoreMode::InMemory;
        }
        "hostfs" => {
            let root = args
                .backstore_root
                .clone()
                .unwrap_or_else(|| workspace.join(".ah").join("backstore"));
            std::fs::create_dir_all(&root)?;
            config.backstore = agentfs_core::BackstoreMode::HostFs {
                root,
                prefer_native_snapshots: true,
            };
        }
        other => anyhow::bail!("unknown --backstore mode: {other}"),
    }

    // Apply --overlay / --overlay-lower-root.
    let overlay_mode = args.overlay.as_deref().unwrap_or("auto");
    match overlay_mode {
        "auto" => {
            if let Some(ref lower) = args.overlay_lower_root {
                config.overlay.lower_root = Some(lower.clone());
            }
            // `for_workspace` already enabled overlay; leave alone.
        }
        "disabled" => {
            config.overlay.enabled = false;
            config.overlay.lower_root = None;
        }
        other => anyhow::bail!("unknown --overlay mode: {other}"),
    }

    // Apply --materialization-mode.
    if let Some(ref m) = args.materialization_mode {
        config.overlay.materialization = match m.as_str() {
            "lazy" => agentfs_core::MaterializationMode::Lazy,
            "eager" => agentfs_core::MaterializationMode::Eager,
            other => anyhow::bail!("unknown --materialization-mode: {other}"),
        };
    }

    // WinFsp-host-specific tweaks layered on top of for_workspace defaults.
    config.case_sensitivity = agentfs_core::CaseSensitivity::InsensitivePreserving;
    config.memory = agentfs_core::MemoryPolicy {
        max_bytes_in_memory: Some(512 * 1024 * 1024),
        spill_directory: None,
    };
    config.limits = agentfs_core::FsLimits {
        max_open_handles: 65536,
        max_branches: 256,
        max_snapshots: 4096,
    };
    config.cache = agentfs_core::CachePolicy {
        attr_ttl_ms: 1000,
        entry_ttl_ms: 1000,
        negative_ttl_ms: 1000,
        enable_readdir_plus: true,
        auto_cache: true,
        writeback_cache: false,
        direct_io: false,
        enable_passthrough: true,
    };
    config.enable_xattrs = true;
    config.enable_ads = true;
    config.track_events = true;

    Ok(config)
}

fn main() -> Result<()> {
    #[cfg(not(target_os = "windows"))]
    {
        anyhow::bail!("agentfs-winfsp-host is Windows-only");
    }

    #[cfg(target_os = "windows")]
    {
        tracing_subscriber::fmt::init();
        let args = Args::parse();

        let _init = winfsp_init()?;

        let config = if let Some(ref config_path) = args.config {
            let data = std::fs::read_to_string(config_path)?;
            serde_json::from_str::<agentfs_core::FsConfig>(&data)?
        } else {
            build_config_from_cli(&args)?
        };

        let core = Arc::new(FsCore::new(config)?);
        let context = AgentFsWinFsp::new(core);

        let mut volume_params = VolumeParams::new();
        volume_params
            .filesystem_name("AgentHarborFS")
            .case_preserved_names(true)
            .case_sensitive_search(true)
            .unicode_on_disk(true)
            .persistent_acls(false)
            .reparse_points(false)
            .named_streams(true)
            .device_control(true)
            .read_only_volume(false)
            .max_component_length(255)
            .sector_size(4096)
            .sectors_per_allocation_unit(1)
            .volume_serial_number(0xA11F_5001);

        let mut host = FileSystemHost::new(volume_params, context)?;
        host.mount(args.mount_point.clone())?;
        host.start()?;

        info!(mount = %args.mount_point, "AgentFS WinFSP host started");
        println!(
            "Mounted AgentFS at {}. Press Ctrl+C to stop.",
            args.mount_point
        );

        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }
}
