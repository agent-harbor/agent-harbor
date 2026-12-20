// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! XPC control plane implementation for FSKit adapter

use super::FsKitAdapter;
use agentharborfs_proto::*;
use ssz::{Decode, Encode};
use std::sync::Arc;

#[cfg(target_os = "macos")]
use tokio::sync::mpsc;

/// The open file handles a `handles.list` prefix covers on this host's
/// mount layout, resolved as the host resolves any path
/// ([`agentharborfs_core::path_classify::resolve_branch_path`]): `/` and
/// `/branches` hold every branch, `/branches/<id>` one branch and
/// `/branches/<id>/…` a path in it. Nothing else on this mount holds an
/// open file, so any other path covers none.
fn handles_count_scope(prefix: &str) -> agentharborfs_core::OpenHandleScope {
    use agentharborfs_core::OpenHandleScope;
    use agentharborfs_core::path_classify::{ResolvedPath, resolve_branch_path};
    match resolve_branch_path(std::path::Path::new(prefix)) {
        ResolvedPath::Root | ResolvedPath::BranchesContainer => OpenHandleScope::Every,
        ResolvedPath::BranchRoot(branch) => OpenHandleScope::Branch(branch),
        ResolvedPath::BranchPath(branch, path) => OpenHandleScope::Under(branch, path),
        ResolvedPath::ControlDir | ResolvedPath::ControlFile | ResolvedPath::NotFound => {
            OpenHandleScope::Nothing
        }
    }
}

/// XPC service for handling control operations
#[cfg(target_os = "macos")]
pub struct XpcControlService {
    #[allow(dead_code)]
    adapter: Arc<FsKitAdapter>,
    service_name: String,
}

#[cfg(target_os = "macos")]
impl XpcControlService {
    pub fn new(adapter: Arc<FsKitAdapter>, service_name: String) -> Self {
        Self {
            adapter,
            service_name,
        }
    }

    /// Start the XPC service
    pub async fn start(&self) -> Result<(), Box<dyn std::error::Error>> {
        tracing::info!(service = %self.service_name, "Starting XPC control service");

        // In a real implementation, this would set up XPC listeners
        // For now, this is a simplified async service
        let (_tx, mut _rx) = mpsc::channel::<String>(32);

        // Simulate XPC message handling
        // tokio::spawn(async move {
        //     while let Some(request) = rx.recv().await {
        //         let response = self.handle_request(&request).await;
        //         // Send response back via XPC
        //         tracing::debug!(?response, "XPC response emitted");
        //     }
        // });

        Ok(())
    }

    /// Handle incoming XPC request
    #[allow(dead_code)]
    async fn handle_request(
        &self,
        request_data: &[u8],
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        // Decode SSZ request
        let request: Request = Request::from_ssz_bytes(request_data)
            .map_err(|e| format!("SSZ decode error: {:?}", e))?;

        // Validate request structure
        if let Err(e) = validate_request(&request) {
            let error = Response::error(format!("{}", e), Some(22)); // EINVAL
            return Ok(error.as_ssz_bytes());
        }

        // Route based on operation
        match request {
            Request::SnapshotCreate((_, req)) => self.handle_snapshot_create(req).await,
            Request::SnapshotList(_) => {
                self.handle_snapshot_list(SnapshotListRequest {}, request.wants_genesis()).await
            }
            Request::SnapshotExport((_, _)) => Ok(Response::error(
                "Snapshot export is not supported by the FSKit host control service".into(),
                Some(libc::ENOTSUP as u32),
            )
            .as_ssz_bytes()),
            Request::SnapshotExportRelease((_, _)) => Ok(Response::error(
                "Snapshot export release is not supported by the FSKit host control service".into(),
                Some(libc::ENOTSUP as u32),
            )
            .as_ssz_bytes()),
            Request::BranchCreate((_, req)) => self.handle_branch_create(req).await,
            // M5: BranchBind removed - use branch directories (/branches/<id>/...) instead
            Request::BranchBind((_, _)) => Ok(Response::error(
                "BranchBind is not supported by FSKit adapter. Use branch directories (/branches/<id>/...) instead.".into(),
                Some(libc::ENOTSUP as u32),
            )
            .as_ssz_bytes()),
            Request::BranchUnbind(_) => todo!("BranchUnbind not implemented for XPC control"),
            Request::BranchDelete(_) => todo!("BranchDelete not implemented for XPC control"),
            Request::FdOpen(_) => todo!("FdOpen not implemented for XPC control"),
            Request::FdDup(_) => todo!("FdDup not implemented for XPC control"),
            Request::DirOpen(_) => todo!("DirOpen not implemented for XPC control"),
            Request::DirRead(_) => todo!("DirRead not implemented for XPC control"),
            Request::DirClose(_) => todo!("DirClose not implemented for XPC control"),
            Request::Readlink(_) => todo!("Readlink not implemented for XPC control"),
            Request::PathOp(_) => todo!("PathOp not implemented for XPC control"),
            // A by-name stat is a filesystem data-path query, served by the
            // daemon (`stat_by_name_response`), not by this control service.
            // Refused rather than `todo!()`: the surrounding arms panic on
            // requests they do not serve, and a panic here takes down the XPC
            // service on input it should simply decline — `SnapshotExport` and
            // `BranchBind` above already decline this way.
            //
            // This arm's absence is why `agentharborfs-fskit-host` stopped
            // compiling: `Request::StatByName` was added to the proto and every
            // other backend updated, but FSKit is macOS-only and so is this
            // crate, so a Linux-only check never saw the non-exhaustive match.
            Request::StatByName((_, _)) => Ok(Response::error(
                "StatByName is a data-path query and is not served by the FSKit host control service".into(),
                Some(libc::ENOTSUP as u32),
            )
            .as_ssz_bytes()),
            Request::InterposeSetGet(_) => todo!("InterposeSetGet not implemented for XPC control"),
            Request::WatchRegisterFSEventsPort(_) => {
                todo!("WatchRegisterFSEventsPort not implemented for XPC control")
            }
            Request::WatchUnregisterFd(_) => {
                todo!("WatchUnregisterFd not implemented for XPC control")
            }
            Request::WatchUnregisterKqueue(_) => {
                todo!("WatchUnregisterKqueue not implemented for XPC control")
            }
            Request::DaemonStateProcesses(_) => {
                todo!("DaemonStateProcesses not implemented for XPC control")
            }
            Request::DaemonStateBackstore(_) => {
                todo!("DaemonStateBackstore not implemented for XPC control")
            }
            Request::DaemonStateStats(_) => {
                todo!("DaemonStateStats not implemented for XPC control")
            }
            Request::DaemonStateFilesystem(_) => {
                todo!("DaemonStateFilesystem not implemented for XPC control")
            }
            // Watch service operations not implemented for XPC control
            Request::WatchRegisterKqueue(_) => {
                todo!("WatchRegisterKqueue not implemented for XPC control")
            }
            Request::WatchRegisterFSEvents(_) => {
                todo!("WatchRegisterFSEvents not implemented for XPC control")
            }
            Request::WatchUnregister(_) => todo!("WatchUnregister not implemented for XPC control"),
            Request::WatchDoorbell(_) => todo!("WatchDoorbell not implemented for XPC control"),
            Request::UpdateDoorbellIdent(_) => {
                todo!("UpdateDoorbellIdent not implemented for XPC control")
            }
            Request::WatchDrainEvents(_) => {
                todo!("WatchDrainEvents not implemented for XPC control")
            }
            Request::QueryDoorbellIdent(_) => {
                todo!("QueryDoorbellIdent not implemented for XPC control")
            }
            Request::FsEventBroadcast(_) => {
                todo!("FsEventBroadcast not implemented for XPC control")
            }
            // Metadata operations not implemented for XPC control
            Request::Stat(_) => todo!("Stat not implemented for XPC control"),
            Request::Lstat(_) => todo!("Lstat not implemented for XPC control"),
            Request::Fstat(_) => todo!("Fstat not implemented for XPC control"),
            Request::Fstatat(_) => todo!("Fstatat not implemented for XPC control"),
            Request::Chmod(_) => todo!("Chmod not implemented for XPC control"),
            Request::Fchmod(_) => todo!("Fchmod not implemented for XPC control"),
            Request::Fchmodat(_) => todo!("Fchmodat not implemented for XPC control"),
            Request::Chown(_) => todo!("Chown not implemented for XPC control"),
            Request::Lchown(_) => todo!("Lchown not implemented for XPC control"),
            Request::Fchown(_) => todo!("Fchown not implemented for XPC control"),
            Request::Fchownat(_) => todo!("Fchownat not implemented for XPC control"),
            Request::Utimes(_) => todo!("Utimes not implemented for XPC control"),
            Request::Futimes(_) => todo!("Futimes not implemented for XPC control"),
            Request::Utimensat(_) => todo!("Utimensat not implemented for XPC control"),
            Request::Futimens(_) => todo!("Futimens not implemented for XPC control"),
            Request::Truncate(_) => todo!("Truncate not implemented for XPC control"),
            Request::Ftruncate(_) => todo!("Ftruncate not implemented for XPC control"),
            Request::Statfs(_) => todo!("Statfs not implemented for XPC control"),
            Request::Fstatfs(_) => todo!("Fstatfs not implemented for XPC control"),
            Request::Rename(_) => todo!("Rename not implemented for XPC control"),
            Request::Renameat(_) => todo!("Renameat not implemented for XPC control"),
            Request::RenameatxNp(_) => todo!("RenameatxNp not implemented for XPC control"),
            Request::Link(_) => todo!("Link not implemented for XPC control"),
            Request::Linkat(_) => todo!("Linkat not implemented for XPC control"),
            Request::Symlink(_) => todo!("Symlink not implemented for XPC control"),
            Request::Symlinkat(_) => todo!("Symlinkat not implemented for XPC control"),
            Request::Unlink(_) => todo!("Unlink not implemented for XPC control"),
            Request::Unlinkat(_) => todo!("Unlinkat not implemented for XPC control"),
            Request::Remove(_) => todo!("Remove not implemented for XPC control"),
            Request::Mkdir(_) => todo!("Mkdir not implemented for XPC control"),
            Request::Mkdirat(_) => todo!("Mkdirat not implemented for XPC control"),
            Request::DirfdOpenDir(_) => todo!("DirfdOpenDir not implemented for XPC control"),
            Request::DirfdCloseFd(_) => todo!("DirfdCloseFd not implemented for XPC control"),
            Request::DirfdDupFd(_) => todo!("DirfdDupFd not implemented for XPC control"),
            Request::DirfdSetCwd(_) => todo!("DirfdSetCwd not implemented for XPC control"),
            Request::DirfdResolvePath(_) => {
                todo!("DirfdResolvePath not implemented for XPC control")
            }
            // New M24.g operations - not implemented for XPC control yet
            Request::Getxattr(_) => todo!("Getxattr not implemented for XPC control"),
            Request::Lgetxattr(_) => todo!("Lgetxattr not implemented for XPC control"),
            Request::Fgetxattr(_) => todo!("Fgetxattr not implemented for XPC control"),
            Request::Setxattr(_) => todo!("Setxattr not implemented for XPC control"),
            Request::Lsetxattr(_) => todo!("Lsetxattr not implemented for XPC control"),
            Request::Fsetxattr(_) => todo!("Fsetxattr not implemented for XPC control"),
            Request::Listxattr(_) => todo!("Listxattr not implemented for XPC control"),
            Request::Llistxattr(_) => todo!("Llistxattr not implemented for XPC control"),
            Request::Flistxattr(_) => todo!("Flistxattr not implemented for XPC control"),
            Request::Removexattr(_) => todo!("Removexattr not implemented for XPC control"),
            Request::Lremovexattr(_) => todo!("Lremovexattr not implemented for XPC control"),
            Request::Fremovexattr(_) => todo!("Fremovexattr not implemented for XPC control"),
            Request::AclGetFile(_) => todo!("AclGetFile not implemented for XPC control"),
            Request::AclSetFile(_) => todo!("AclSetFile not implemented for XPC control"),
            Request::AclGetFd(_) => todo!("AclGetFd not implemented for XPC control"),
            Request::AclSetFd(_) => todo!("AclSetFd not implemented for XPC control"),
            Request::AclDeleteDefFile(_) => {
                todo!("AclDeleteDefFile not implemented for XPC control")
            }
            Request::Chflags(_) => todo!("Chflags not implemented for XPC control"),
            Request::Lchflags(_) => todo!("Lchflags not implemented for XPC control"),
            Request::Fchflags(_) => todo!("Fchflags not implemented for XPC control"),
            Request::Getattrlist(_) => todo!("Getattrlist not implemented for XPC control"),
            Request::Setattrlist(_) => todo!("Setattrlist not implemented for XPC control"),
            Request::Getattrlistbulk(_) => todo!("Getattrlistbulk not implemented for XPC control"),
            Request::Copyfile(_) => todo!("Copyfile not implemented for XPC control"),
            Request::Fcopyfile(_) => todo!("Fcopyfile not implemented for XPC control"),
            Request::Clonefile(_) => todo!("Clonefile not implemented for XPC control"),
            Request::Fclonefileat(_) => todo!("Fclonefileat not implemented for XPC control"),
            Request::FSEventsTranslatePaths(_) => {
                todo!("FSEventsTranslatePaths not implemented for XPC control")
            }
            Request::BranchList(_) => self.handle_branch_list(request.wants_genesis()).await,
            Request::Rmdir(_) => todo!("Rmdir not implemented for XPC control"),
            Request::Mkfifo(_) | Request::Mkfifoat(_) => todo!("Mkfifo not implemented for XPC control"),
            Request::AnnounceCrossProcessHandle(_) => {
                todo!("AnnounceCrossProcessHandle not implemented for XPC control")
            }
            Request::ResolveUnknownHandle(_) => {
                todo!("ResolveUnknownHandle not implemented for XPC control")
            }
            Request::ListCrossProcessHandlesForPid(_) => {
                todo!("ListCrossProcessHandlesForPid not implemented for XPC control")
            }
            Request::CloseSession(_) => todo!("CloseSession not implemented for XPC control"),
            Request::SnapshotInfo(_) => todo!("SnapshotInfo not implemented for XPC control"),
            // Link nodes for Windows links (Windows-Sandbox-Transparency M2,
            // M3) are a verb of the Windows interpose daemon, never of this
            // host.
            Request::LinkCreate(_) | Request::LinkQuery(_) | Request::LinkDelete(_) => {
                Ok(Response::error(
                    "Windows link requests are not supported by the FSKit host control service"
                        .into(),
                    Some(libc::ENOTSUP as u32),
                )
                .as_ssz_bytes())
            }
            // Handle-based FS verbs (remote / interpose mode) are served by the
            // AgentHarborFS daemon and the filesystem itself, not the FSKit host's
            // snapshot/branch control service.
            Request::Fs(_) => Ok(Response::error(
                "Handle-based FS requests are not supported by the FSKit host control service"
                    .into(),
                Some(libc::ENOTSUP as u32),
            )
            .as_ssz_bytes()),
            // The delete-disposition check is a verb of the Windows interpose
            // daemon, never of this host.
            Request::RmdirCheck(_) => Ok(Response::error(
                "Directory-removal checks are not supported by the FSKit host control service"
                    .into(),
                Some(libc::ENOTSUP as u32),
            )
            .as_ssz_bytes()),
            // Shared opens are the Windows interpose daemon's (handles passed
            // between processes), never this host's.
            Request::ReleaseSharedOpen(_)
            | Request::SetSharedDelete(_)
            | Request::ShareOpen(_) => Ok(Response::error(
                "Shared-open requests are not supported by the FSKit host control service"
                    .into(),
                Some(libc::ENOTSUP as u32),
            )
            .as_ssz_bytes()),
            // The instance-identity handshake belongs to the WinFsp host and
            // its launcher (`agentharborfs_proto::host_identity`).
            Request::HostIdentity(_) => Ok(Response::error(
                "Host identity requests are not supported by the FSKit host control service"
                    .into(),
                Some(libc::ENOTSUP as u32),
            )
            .as_ssz_bytes()),
            // Bound control channels (a per-branch endpoint for a hosted
            // session) are the AgentHarborFS daemon's
            // (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md`
            // § Bound control channels); this host has none to hand out.
            Request::BranchEndpoint((_, _)) => Ok(Response::error(
                "Branch endpoints are not supported by the FSKit host control service".into(),
                Some(libc::ENOTSUP as u32),
            )
            .as_ssz_bytes()),
            // `handles.list`: how many open file handles lie under a path,
            // and nothing more (`AgentHarborFS-Control-Messages.md`
            // § Operations). No caller of this service is daemon-scoped, so
            // it answers with counts, never the owners, ids or paths of other
            // processes' opens.
            Request::HandlesList((_, req)) => Ok(self
                .adapter
                .core()
                .handles_count_reply(&req, handles_count_scope)
                .as_ssz_bytes()),
            // `snapshot.delete`: `EBUSY` while a live branch was made from
            // the snapshot (`AgentHarborFS-Control-Messages.md` § Operations).
            Request::SnapshotDelete((_, req)) => {
                let snapshot_str = String::from_utf8_lossy(&req.snapshot).to_string();
                let response = match snapshot_str.parse::<agentharborfs_core::SnapshotId>() {
                    Err(_) => Response::error("Invalid snapshot ID".into(), Some(22)),
                    Ok(id) => match self.adapter.core().snapshot_delete_reclaiming(id) {
                        Ok(reclaimed) => Response::snapshot_delete(req.snapshot.clone(), reclaimed),
                        Err(agentharborfs_core::FsError::Busy) => Response::error(
                            format!("snapshot {snapshot_str} is in use: a live branch was made from it"),
                            Some(libc::EBUSY as u32),
                        ),
                        Err(e) => Response::error(format!("{:?}", e), Some(libc::EIO as u32)),
                    },
                };
                Ok(response.as_ssz_bytes())
            }
        }
    }

    #[allow(dead_code)]
    async fn handle_snapshot_create(
        &self,
        request: SnapshotCreateRequest,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let name_str = request.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
        match self.adapter.core().snapshot_create(name_str.as_deref()) {
            Ok(snapshot_id) => {
                // Get snapshot name from the list
                let snapshots = self.adapter.core().snapshot_list();
                let name = snapshots
                    .iter()
                    .find(|(id, _)| *id == snapshot_id)
                    .and_then(|(_, name)| name.clone());

                let response = Response::snapshot_create(SnapshotInfo {
                    id: snapshot_id.to_string().into_bytes(),
                    name: name.map(|s| s.into_bytes()),
                });
                Ok(response.as_ssz_bytes())
            }
            Err(e) => {
                let response = Response::error(format!("{:?}", e), Some(self.map_error_code(&e)));
                Ok(response.as_ssz_bytes())
            }
        }
    }

    #[allow(dead_code)]
    async fn handle_snapshot_list(
        &self,
        _request: SnapshotListRequest,
        with_genesis: bool,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let snapshot_infos = self
            .adapter
            .core()
            .snapshot_records()
            .into_iter()
            .map(|s| agentharborfs_proto::SnapshotGenesisInfo {
                id: s.id.to_string().into_bytes(),
                name: s.name.map(String::into_bytes),
                source_branch: s
                    .source_branch
                    .map(|b| b.to_string())
                    .unwrap_or_default()
                    .into_bytes(),
                orphaned: s.orphaned,
            })
            .collect();

        let response = Response::snapshot_list_reply(with_genesis, snapshot_infos);
        Ok(response.as_ssz_bytes())
    }

    #[allow(dead_code)]
    async fn handle_branch_create(
        &self,
        request: BranchCreateRequest,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let from_str = String::from_utf8_lossy(&request.from).to_string();
        let name_str = request.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
        match self.adapter.core().branch_create_from_snapshot(
            from_str.parse().map_err(|_| "Invalid snapshot ID")?,
            name_str.as_deref(),
        ) {
            Ok(branch_id) => {
                // Get branch info from the list
                let branches = self.adapter.core().branch_list();
                let info = branches.iter().find(|b| b.id == branch_id).ok_or("Branch not found")?;

                let response = Response::branch_create(BranchInfo {
                    id: info.id.to_string().into_bytes(),
                    name: info.name.clone().map(|s| s.into_bytes()),
                    parent: info.parent.map(|p| p.to_string()).unwrap_or_default().into_bytes(),
                });
                Ok(response.as_ssz_bytes())
            }
            Err(e) => {
                let response = Response::error(format!("{:?}", e), Some(self.map_error_code(&e)));
                Ok(response.as_ssz_bytes())
            }
        }
    }

    #[allow(dead_code)]
    async fn handle_branch_list(
        &self,
        with_genesis: bool,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let branches = self.adapter.core().branch_list();
        let branch_infos = branches
            .into_iter()
            .map(|b| agentharborfs_proto::BranchGenesisInfo {
                id: b.id.to_string().into_bytes(),
                name: b.name.clone().map(|s| s.into_bytes()),
                parent: b.parent.map(|p| p.to_string()).unwrap_or_default().into_bytes(),
                parent_branch: b
                    .parent_branch
                    .map(|b| b.to_string())
                    .unwrap_or_default()
                    .into_bytes(),
            })
            .collect();

        let response = Response::branch_list_reply(with_genesis, branch_infos);
        Ok(response.as_ssz_bytes())
    }

    // M5: handle_branch_bind removed - BranchBind is not supported in FSKit adapter.
    // Use branch directories (/branches/<id>/...) instead.

    #[allow(dead_code)]
    fn map_error_code(&self, error: &agentharborfs_core::FsError) -> u32 {
        match error {
            agentharborfs_core::FsError::NotFound => 2, // ENOENT
            agentharborfs_core::FsError::AlreadyExists => 17, // EEXIST
            agentharborfs_core::FsError::AccessDenied => 13, // EACCES
            agentharborfs_core::FsError::OperationNotPermitted => 1, // EPERM
            agentharborfs_core::FsError::InvalidArgument => 22, // EINVAL
            agentharborfs_core::FsError::Busy => 16,    // EBUSY
            agentharborfs_core::FsError::NoSpace => 28, // ENOSPC
            agentharborfs_core::FsError::Unsupported => 95, // ENOTSUP
            _ => 5,                                     // EIO
        }
    }
}

/// Stub XPC implementation for non-macOS
#[cfg(not(target_os = "macos"))]
pub struct XpcControlService;

#[cfg(not(target_os = "macos"))]
impl XpcControlService {
    pub fn new(_adapter: Arc<FsKitAdapter>, _service_name: String) -> Self {
        Self
    }

    pub async fn start(&self) -> Result<(), Box<dyn std::error::Error>> {
        Err("XPC is only available on macOS".into())
    }
}

#[cfg(test)]
mod tests {
    use super::handles_count_scope;
    use agentharborfs_core::{BranchId, OpenHandleScope};
    use std::path::PathBuf;

    /// A `handles.list` prefix covers what the host serves under that path,
    /// in that branch, and nothing outside this mount's branch directories.
    #[test]
    fn a_prefix_covers_what_the_host_serves_under_it() {
        let branch = BranchId(0x1234);
        assert_eq!(handles_count_scope("/"), OpenHandleScope::Every);
        assert_eq!(handles_count_scope("/branches"), OpenHandleScope::Every);
        assert_eq!(
            handles_count_scope(&format!("/branches/{branch}")),
            OpenHandleScope::Branch(branch)
        );
        assert_eq!(
            handles_count_scope(&format!("/branches/{branch}/case/sub")),
            OpenHandleScope::Under(branch, PathBuf::from("/case/sub"))
        );
        for nothing in [
            "/case",
            "/.agentharborfs",
            "/.agentharborfs/control",
            "/branches/zz",
        ] {
            assert_eq!(
                handles_count_scope(nothing),
                OpenHandleScope::Nothing,
                "{nothing}"
            );
        }
    }

    /// The host's control service answers `handles.list` with the count
    /// reply, whatever the prefix: its encoded reply holds neither an open
    /// file's name nor its opener's PID. A real core and the service's own
    /// request dispatch; nothing is mocked.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn handles_list_on_the_host_service_is_a_count_reply() {
        use super::XpcControlService;
        use crate::{FsKitAdapter, FsKitConfig};
        use agentharborfs_core::{FsConfig, OpenOptions};
        use agentharborfs_proto::{Request, Response};
        use ssz::{Decode, Encode};
        use std::path::Path;
        use std::sync::Arc;

        const SECRET_NAME: &str = "secret-name-3f9a";
        const OWNER: u32 = 0x5EC0_4D3D;
        let adapter = Arc::new(
            FsKitAdapter::new(FsKitConfig {
                fs_config: FsConfig::default(),
                mount_point: "/nonexistent-agentharborfs-xpc-test".to_string(),
                xpc_service_name: None,
            })
            .expect("adapter"),
        );
        let core = adapter.core().clone();
        let pid = core.register_process(OWNER, 1, 501, 20);
        let rw = OpenOptions {
            read: true,
            write: true,
            ..OpenOptions::default()
        };
        let file = format!("/case/{SECRET_NAME}");
        core.mkdir(&pid, Path::new("/case"), 0o755).expect("mkdir");
        let created = core.create(&pid, Path::new(&file), &rw).expect("create");
        core.close(&pid, created).expect("close the create");
        let snapshot = core.snapshot_create(None).expect("snapshot");
        let branch = core.branch_create_from_snapshot(snapshot, None).expect("branch");
        let held = core.open_in_branch(branch, &pid, Path::new(&file), &rw).expect("open");

        let service = XpcControlService::new(adapter, "test".to_string());
        let contains = |haystack: &[u8], needle: &[u8]| {
            haystack.windows(needle.len()).any(|window| window == needle)
        };
        for prefix in [
            "/".to_string(),
            format!("/branches/{branch}"),
            format!("/branches/{branch}/case"),
        ] {
            let raw = service
                .handle_request(&Request::handles_list(prefix.clone()).as_ssz_bytes())
                .await
                .expect("a reply");
            let reply = Response::from_ssz_bytes(&raw).expect("an SSZ reply");
            assert!(
                matches!(reply, Response::HandlesCount(ref r)
                    if r.total == 1 && r.write == 1 && r.path_prefix == prefix.as_bytes()),
                "handles.list {prefix} on the host service must be a count reply of 1, \
                 got {reply:?}"
            );
            assert!(
                !contains(&raw, SECRET_NAME.as_bytes()),
                "handles.list {prefix} disclosed an open file's name: {reply:?}"
            );
            assert!(
                !contains(&raw, &OWNER.to_le_bytes()) && !contains(&raw, &OWNER.to_be_bytes()),
                "handles.list {prefix} disclosed an opener's PID: {reply:?}"
            );
        }
        core.close(&pid, held).expect("close");
    }
}
