// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS snapshot provider implementation.
//!
//! The provider bootstraps a lightweight AgentFS daemon (macOS only for now),
//! issues control-plane requests over the SSZ protocol to create snapshots and
//! branches, and tracks per-workspace cleanup tokens so the orchestrator can
//! tear down resources even after crashes.

use ah_fs_snapshots_traits::{
    Error, FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, Result, SnapshotInfo,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};

#[cfg(all(feature = "agentfs", any(target_os = "macos", target_os = "linux")))]
use ah_fs_snapshots_traits::generate_unique_id;
#[cfg(all(feature = "agentfs", any(target_os = "macos", target_os = "linux")))]
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[cfg_attr(feature = "agentfs", allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlatformSupport {
    Supported,
    Unsupported(&'static str),
}

impl PlatformSupport {
    #[cfg(all(feature = "agentfs", any(target_os = "macos", target_os = "linux")))]
    fn detect() -> Self {
        PlatformSupport::Supported
    }

    #[cfg(not(all(feature = "agentfs", any(target_os = "macos", target_os = "linux"))))]
    fn detect() -> Self {
        PlatformSupport::Unsupported("AgentFS provider not compiled; enable the `agentfs` feature")
    }
}

#[allow(dead_code)] // Reserved for future use
const META_SESSION_TOKEN: &str = "agentfs.session.token";
#[allow(dead_code)] // Reserved for future use
const META_BRANCH_ID: &str = "agentfs.branch.id";
#[allow(dead_code)] // Reserved for future use
const META_SOCKET_PATH: &str = "agentfs.socket.path";
#[allow(dead_code)] // Reserved for future use
const META_SNAPSHOT_ID: &str = "agentfs.snapshot.id";

pub struct AgentFsProvider {
    platform: PlatformSupport,
    _state: Arc<Mutex<AgentFsState>>,
}

impl AgentFsProvider {
    pub fn new() -> Self {
        Self {
            platform: PlatformSupport::detect(),
            _state: Arc::new(Mutex::new(AgentFsState::default())),
        }
    }

    fn experimental_flag_enabled() -> bool {
        #[cfg(all(feature = "agentfs", target_os = "linux"))]
        {
            true
        }

        #[cfg(not(all(feature = "agentfs", target_os = "linux")))]
        {
            std::env::var("AH_ENABLE_AGENTFS_PROVIDER")
                .map(|value| value != "0")
                .unwrap_or(false)
        }
    }

    #[cfg(feature = "agentfs")]
    #[allow(dead_code)] // Reserved for future use
    fn unsupported_mode(mode: WorkingCopyMode) -> Result<PreparedWorkspace> {
        Err(Error::provider(format!(
            "AgentFS provider does not support {:?} working-copy mode yet",
            mode
        )))
    }

    #[cfg(all(feature = "agentfs", target_os = "linux"))]
    fn prepare_fuse_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        self.prepare_fuse_workspace_impl(repo, mode, None)
    }

    /// Prepare a FUSE workspace, optionally reusing an existing branch.
    ///
    /// If `branch_id` is provided, binds to that branch instead of creating a new one.
    /// This allows files to persist across sandbox invocations.
    #[cfg(all(feature = "agentfs", target_os = "linux"))]
    fn prepare_fuse_workspace_impl(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
        branch_id: Option<&str>,
    ) -> Result<PreparedWorkspace> {
        let requested_mode = match mode {
            WorkingCopyMode::Auto | WorkingCopyMode::CowOverlay => WorkingCopyMode::CowOverlay,
            other => return Self::unsupported_mode(other),
        };

        let workspace = fuse::FuseWorkspace::discover(repo)?;
        let control = workspace.control.clone();

        let (branch_id, current_snapshot) = if let Some(existing_branch_id) = branch_id {
            // Reuse existing branch - just bind to it
            tracing::info!(
                branch_id = %existing_branch_id,
                "Reusing existing AgentFS branch"
            );
            control.branch_bind(existing_branch_id, Some(std::process::id()))?;
            (existing_branch_id.to_string(), None)
        } else {
            // Create new snapshot and branch
            let snapshot = control.snapshot_create(None)?;
            let branch_name = format!("branch-{}", generate_unique_id());
            let branch = control.branch_create(&snapshot.id, Some(&branch_name))?;
            control.branch_bind(&branch.id, Some(std::process::id()))?;
            (branch.id, Some(snapshot.id))
        };

        let cleanup_token = format!("agentfs:{}:{}", branch_id, generate_unique_id());
        let session = FuseSession {
            control,
            cleanup_token: cleanup_token.clone(),
            workspace_path: workspace.workspace_path.clone(),
            mount_root: workspace.mount_root.clone(),
            branch_id: branch_id.clone(),
            current_snapshot: Mutex::new(current_snapshot),
            mode: requested_mode,
        };

        self._state
            .lock()
            .expect("AgentFS provider state poisoned")
            .sessions
            .insert(cleanup_token.clone(), session);

        Ok(PreparedWorkspace {
            exec_path: workspace.workspace_path,
            working_copy: requested_mode,
            provider: SnapshotProviderKind::AgentFs,
            cleanup_token,
        })
    }

    /// Prepare a writable workspace using an existing branch.
    ///
    /// This allows files to persist across sandbox invocations by reusing
    /// the same branch instead of creating a new one each time.
    pub fn prepare_writable_workspace_with_branch(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
        branch_id: &str,
    ) -> Result<PreparedWorkspace> {
        tracing::debug!(
            repo = %repo.display(),
            mode = ?mode,
            branch_id = %branch_id,
            "AgentFS prepare_writable_workspace_with_branch invoked"
        );

        if !Self::experimental_flag_enabled() {
            return Err(Error::provider(
                "AgentFS provider is experimental; set AH_ENABLE_AGENTFS_PROVIDER=1 to enable it",
            ));
        }

        if !repo.exists() {
            return Err(Error::provider(format!(
                "AgentFS repository path does not exist: {}",
                repo.display()
            )));
        }
        if !repo.is_dir() {
            return Err(Error::provider(format!(
                "AgentFS repository path is not a directory: {}",
                repo.display()
            )));
        }

        match self.platform {
            PlatformSupport::Supported => {}
            PlatformSupport::Unsupported(reason) => {
                return Err(Error::provider(reason));
            }
        }

        #[cfg(all(feature = "agentfs", target_os = "linux"))]
        {
            self.prepare_fuse_workspace_impl(repo, mode, Some(branch_id))
        }

        #[cfg(not(all(feature = "agentfs", target_os = "linux")))]
        {
            let _ = branch_id;
            Err(Error::provider(
                "Branch reuse is only supported on Linux with FUSE",
            ))
        }
    }
}

impl Default for AgentFsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FsSnapshotProvider for AgentFsProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::AgentFs
    }

    fn detect_capabilities(&self, repo: &Path) -> ProviderCapabilities {
        match self.platform {
            PlatformSupport::Supported => {
                let mut notes =
                    vec!["AgentFS control-plane integration available on this platform".into()];

                #[cfg(not(all(feature = "agentfs", target_os = "linux")))]
                if !Self::experimental_flag_enabled() {
                    notes.push(
                        "Set AH_ENABLE_AGENTFS_PROVIDER=1 to opt into AgentFS provider experiments."
                            .into(),
                    );
                }

                let mut score = 0;
                if Self::experimental_flag_enabled() {
                    #[cfg(all(feature = "agentfs", target_os = "linux"))]
                    {
                        match fuse::FuseWorkspace::discover(repo) {
                            Ok(workspace) => {
                                notes.push(format!(
                                    "Detected AgentFS FUSE mount at {}",
                                    workspace.mount_root.display()
                                ));
                                score = 80;
                            }
                            Err(err) => {
                                notes.push(format!(
                                    "AgentFS FUSE mount unavailable for {}: {}",
                                    repo.display(),
                                    err
                                ));
                                // Provide a baseline score to indicate AgentFS is available
                                // as an experimental provider, even without a FUSE mount.
                                // This allows the CLI to report AgentFS as an option while
                                // indicating it's not currently configured.
                                // Score of 5 ensures Git (score 10) is preferred when available.
                                score = 5;
                            }
                        }
                    }

                    #[cfg(not(all(feature = "agentfs", target_os = "linux")))]
                    {
                        let _ = repo;
                        score = 70;
                    }
                }

                ProviderCapabilities {
                    kind: self.kind(),
                    score,
                    supports_cow_overlay: true,
                    notes,
                }
            }
            PlatformSupport::Unsupported(reason) => ProviderCapabilities {
                kind: self.kind(),
                score: 0,
                supports_cow_overlay: false,
                notes: vec![reason.to_string()],
            },
        }
    }

    #[allow(clippy::needless_return)]
    fn prepare_writable_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        tracing::debug!(
            repo = %repo.display(),
            mode = ?mode,
            "AgentFS prepare_writable_workspace invoked"
        );
        if !Self::experimental_flag_enabled() {
            return Err(Error::provider(
                "AgentFS provider is experimental; set AH_ENABLE_AGENTFS_PROVIDER=1 to enable it",
            ));
        }

        if !repo.exists() {
            tracing::debug!(
                repo = %repo.display(),
                "AgentFS prepare_writable_workspace: repository path missing"
            );
            return Err(Error::provider(format!(
                "AgentFS repository path does not exist: {}",
                repo.display()
            )));
        }
        if !repo.is_dir() {
            tracing::debug!(
                repo = %repo.display(),
                "AgentFS prepare_writable_workspace: repository path not a directory"
            );
            return Err(Error::provider(format!(
                "AgentFS repository path is not a directory: {}",
                repo.display()
            )));
        }

        match self.platform {
            PlatformSupport::Supported => {}
            PlatformSupport::Unsupported(reason) => {
                return Err(Error::provider(reason));
            }
        }

        #[cfg(all(feature = "agentfs", target_os = "macos"))]
        {
            let requested_mode = match mode {
                WorkingCopyMode::Auto | WorkingCopyMode::CowOverlay => WorkingCopyMode::CowOverlay,
                other => return Self::unsupported_mode(other),
            };

            let repo_canonical = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
            let harness = {
                let mut state_guard = self._state.lock().expect("AgentFS provider state poisoned");
                let existing_repo = state_guard.harness_repo.clone();
                if let Some(existing_repo) = existing_repo.as_ref() {
                    if existing_repo != &repo_canonical {
                        if state_guard.sessions.is_empty() {
                            state_guard.harness = None;
                            state_guard.harness_repo = None;
                            state_guard.base_snapshot_id = None;
                        } else {
                            return Err(Error::provider(format!(
                                "AgentFS provider already initialized for repo {}; cannot prepare workspace for {} while sessions are active",
                                existing_repo.display(),
                                repo.display()
                            )));
                        }
                    }
                }

                match state_guard.harness.clone() {
                    Some(existing) => {
                        if state_guard.harness_repo.is_none() {
                            state_guard.harness_repo = Some(repo_canonical.clone());
                        }
                        existing
                    }
                    None => {
                        let harness = runtime::AgentFsHarness::start(repo)
                            .map_err(|e| Error::provider(e.to_string()))?;
                        state_guard.harness = Some(harness.clone());
                        state_guard.harness_repo = Some(repo_canonical.clone());
                        state_guard.base_snapshot_id = None;
                        harness
                    }
                }
            };

            self.prepare_agentfs_workspace(harness, repo, requested_mode)
        }

        #[cfg(all(feature = "agentfs", target_os = "linux"))]
        {
            return self.prepare_fuse_workspace(repo, mode);
        }

        #[cfg(not(all(feature = "agentfs", any(target_os = "macos", target_os = "linux"))))]
        {
            let _ = repo;
            let _ = mode;
            Err(Error::provider(
                "AgentFS provider is not compiled for this platform",
            ))
        }
    }

    #[allow(clippy::needless_return)]
    fn snapshot_now(&self, ws: &PreparedWorkspace, label: Option<&str>) -> Result<SnapshotRef> {
        #[cfg(all(feature = "agentfs", target_os = "macos"))]
        {
            let (harness, cleanup_token, branch_id) = {
                let state_guard = self._state.lock().expect("AgentFS provider state poisoned");
                let session = state_guard.sessions.get(&ws.cleanup_token).ok_or_else(|| {
                    Error::provider(format!(
                        "Unknown AgentFS workspace cleanup token: {}",
                        ws.cleanup_token
                    ))
                })?;
                (
                    session.harness.clone(),
                    session.cleanup_token.clone(),
                    session.branch_id.clone(),
                )
            };

            let label = label.map(|s| s.to_string());
            let snapshot =
                with_agentfs_client(&harness, |client| client.snapshot_create(label.clone()))?;

            // Update session's latest snapshot.
            if let Some(state_session) = self
                ._state
                .lock()
                .expect("AgentFS provider state poisoned")
                .sessions
                .get(&ws.cleanup_token)
            {
                *state_session
                    .current_snapshot
                    .lock()
                    .expect("AgentFS session snapshot state poisoned") = Some(snapshot.id.clone());
            }

            let mut meta = HashMap::new();
            meta.insert(META_SESSION_TOKEN.into(), cleanup_token.clone());
            meta.insert(META_BRANCH_ID.into(), branch_id);
            meta.insert(
                META_SOCKET_PATH.into(),
                harness.socket_path().display().to_string(),
            );
            meta.insert(META_SNAPSHOT_ID.into(), snapshot.id.clone());

            Ok(SnapshotRef {
                id: snapshot.id,
                label: snapshot.name,
                provider: SnapshotProviderKind::AgentFs,
                meta,
            })
        }

        #[cfg(all(feature = "agentfs", target_os = "linux"))]
        {
            let (control, branch_id) = {
                let state_guard = self._state.lock().expect("AgentFS provider state poisoned");
                let session = state_guard.sessions.get(&ws.cleanup_token).ok_or_else(|| {
                    Error::provider(format!(
                        "Unknown AgentFS workspace cleanup token: {}",
                        ws.cleanup_token
                    ))
                })?;
                (session.control.clone(), session.branch_id.clone())
            };

            let snapshot = control.snapshot_create(label)?;

            if let Some(session) = self
                ._state
                .lock()
                .expect("AgentFS provider state poisoned")
                .sessions
                .get(&ws.cleanup_token)
            {
                *session
                    .current_snapshot
                    .lock()
                    .expect("AgentFS session snapshot state poisoned") = Some(snapshot.id.clone());
            }

            let mut meta = HashMap::new();
            meta.insert(META_SESSION_TOKEN.into(), ws.cleanup_token.clone());
            meta.insert(META_BRANCH_ID.into(), branch_id);
            meta.insert(META_SNAPSHOT_ID.into(), snapshot.id.clone());

            return Ok(SnapshotRef {
                id: snapshot.id,
                label: snapshot.label,
                provider: SnapshotProviderKind::AgentFs,
                meta,
            });
        }

        #[cfg(not(all(feature = "agentfs", any(target_os = "macos", target_os = "linux"))))]
        {
            let _ = ws;
            let _ = label;
            Err(Error::provider(
                "AgentFS provider is not compiled for this platform",
            ))
        }
    }

    #[allow(clippy::needless_return)]
    fn mount_readonly(&self, snap: &SnapshotRef) -> Result<PathBuf> {
        #[cfg(all(feature = "agentfs", target_os = "macos"))]
        {
            let session_token = snap
                .meta
                .get(META_SESSION_TOKEN)
                .cloned()
                .ok_or_else(|| Error::provider("AgentFS snapshot missing session metadata"))?;
            let snapshot_id =
                snap.meta.get(META_SNAPSHOT_ID).cloned().unwrap_or_else(|| snap.id.clone());

            let (harness, workspace_path) = {
                let state_guard = self._state.lock().expect("AgentFS provider state poisoned");
                let session = state_guard.sessions.get(&session_token).ok_or_else(|| {
                    Error::provider(format!(
                        "AgentFS session referenced by snapshot not found: {}",
                        session_token
                    ))
                })?;
                (session.harness.clone(), session.workspace_path.clone())
            };

            let export_result = {
                let mut client = harness.connect().map_err(|e| Error::provider(e.to_string()))?;
                client.snapshot_export(&snapshot_id)
            };

            let (readonly_path, readonly_export) = match export_result {
                Ok(export) => (
                    export.path.clone(),
                    ReadonlyExport::Daemon {
                        cleanup_token: export.cleanup_token.clone(),
                    },
                ),
                Err(err) => {
                    let msg = err.to_string();
                    let export_dir = tempfile::Builder::new()
                        .prefix("agentfs-export-fallback-")
                        .tempdir()
                        .map_err(|e| Error::provider(e.to_string()))?;

                    let copy_result = copy_workspace_tree(&workspace_path, export_dir.path());
                    if let Err(copy_err) = copy_result {
                        return Err(Error::provider(format!(
                            "AgentFS snapshot_export failed ({msg}); fallback copy failed: {copy_err}"
                        )));
                    }

                    tracing::warn!(
                        error = %msg,
                        "AgentFS snapshot_export failed; used best-effort fallback copy"
                    );

                    (
                        export_dir.path().to_path_buf(),
                        ReadonlyExport::Local {
                            _temp_dir: export_dir,
                        },
                    )
                }
            };

            {
                let mut state_guard = self._state.lock().expect("AgentFS provider state poisoned");
                if let Some(session) = state_guard.sessions.get_mut(&session_token) {
                    session.readonly_exports.push(readonly_export);
                    return Ok(readonly_path);
                }
            }

            match &readonly_export {
                ReadonlyExport::Daemon { cleanup_token } => {
                    let mut client =
                        harness.connect().map_err(|e| Error::provider(e.to_string()))?;
                    client
                        .snapshot_export_release(cleanup_token)
                        .map_err(|e| Error::provider(e.to_string()))?;
                }
                ReadonlyExport::Local { .. } => {}
            }

            return Err(Error::provider(format!(
                "AgentFS session referenced by snapshot not found: {}",
                session_token
            )));
        }

        #[cfg(all(feature = "agentfs", target_os = "linux"))]
        {
            let _ = snap;
            return Err(Error::provider(
                "AgentFS FUSE snapshot exports are not yet supported",
            ));
        }

        #[cfg(not(all(feature = "agentfs", any(target_os = "macos", target_os = "linux"))))]
        {
            let _ = snap;
            Err(Error::provider(
                "AgentFS provider is not compiled for this platform",
            ))
        }
    }

    #[allow(clippy::needless_return)]
    fn branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        #[cfg(all(feature = "agentfs", target_os = "macos"))]
        {
            let session_token = snap
                .meta
                .get(META_SESSION_TOKEN)
                .ok_or_else(|| Error::provider("AgentFS snapshot missing session metadata"))?;
            let snapshot_id =
                snap.meta.get(META_SNAPSHOT_ID).cloned().unwrap_or_else(|| snap.id.clone());

            let requested_mode = match mode {
                WorkingCopyMode::Auto | WorkingCopyMode::CowOverlay => WorkingCopyMode::CowOverlay,
                other => return Self::unsupported_mode(other),
            };

            let (harness, workspace_path, source_repo, session_mode) = {
                let state_guard = self._state.lock().expect("AgentFS provider state poisoned");
                let session = state_guard.sessions.get(session_token).ok_or_else(|| {
                    Error::provider(format!(
                        "AgentFS session referenced by snapshot not found: {}",
                        session_token
                    ))
                })?;
                let workspace_path =
                    session.harness.workspace_path().map_err(|e| Error::provider(e.to_string()))?;
                (
                    session.harness.clone(),
                    workspace_path,
                    session.source_repo.clone(),
                    session.mode,
                )
            };

            if requested_mode != session_mode {
                return Err(Error::provider(format!(
                    "AgentFS workspace was prepared with {:?} but {:?} was requested",
                    session_mode, requested_mode
                )));
            }

            let branch_name = format!("branch-{}", generate_unique_id());
            let branch = with_agentfs_client(&harness, |client| {
                client.branch_create(&snapshot_id, Some(branch_name.clone()))
            })?;
            with_agentfs_client(&harness, |client| {
                client.branch_bind(&branch.id, Some(std::process::id()))
            })?;

            let cleanup_token = format!("agentfs:{}:{}", branch.id, generate_unique_id());
            let session = AgentFsSession {
                harness,
                cleanup_token: cleanup_token.clone(),
                workspace_path: workspace_path.clone(),
                source_repo,
                branch_id: branch.id.clone(),
                current_snapshot: Mutex::new(Some(snapshot_id.clone())),
                mode: requested_mode,
                readonly_exports: Vec::new(),
            };

            self._state
                .lock()
                .expect("AgentFS provider state poisoned")
                .sessions
                .insert(cleanup_token.clone(), session);

            let workspace = PreparedWorkspace {
                exec_path: workspace_path,
                working_copy: requested_mode,
                provider: SnapshotProviderKind::AgentFs,
                cleanup_token,
            };

            Ok(workspace)
        }

        #[cfg(all(feature = "agentfs", target_os = "linux"))]
        {
            let session_token = snap
                .meta
                .get(META_SESSION_TOKEN)
                .ok_or_else(|| Error::provider("AgentFS snapshot missing session metadata"))?;
            let snapshot_id =
                snap.meta.get(META_SNAPSHOT_ID).cloned().unwrap_or_else(|| snap.id.clone());

            let requested_mode = match mode {
                WorkingCopyMode::Auto | WorkingCopyMode::CowOverlay => WorkingCopyMode::CowOverlay,
                other => return Self::unsupported_mode(other),
            };

            let (control, workspace_path, mount_root, session_mode) = {
                let state_guard = self._state.lock().expect("AgentFS provider state poisoned");
                let session = state_guard.sessions.get(session_token).ok_or_else(|| {
                    Error::provider(format!(
                        "AgentFS session referenced by snapshot not found: {}",
                        session_token
                    ))
                })?;
                (
                    session.control.clone(),
                    session.workspace_path.clone(),
                    session.mount_root.clone(),
                    session.mode,
                )
            };

            if requested_mode != session_mode {
                return Err(Error::provider(format!(
                    "AgentFS workspace was prepared with {:?} but {:?} was requested",
                    session_mode, requested_mode
                )));
            }

            let branch_name = format!("branch-{}", generate_unique_id());
            let branch = control.branch_create(&snapshot_id, Some(&branch_name))?;
            control.branch_bind(&branch.id, Some(std::process::id()))?;

            let cleanup_token = format!("agentfs:{}:{}", branch.id, generate_unique_id());
            let session = FuseSession {
                control,
                cleanup_token: cleanup_token.clone(),
                workspace_path: workspace_path.clone(),
                mount_root,
                branch_id: branch.id.clone(),
                current_snapshot: Mutex::new(Some(snapshot_id.clone())),
                mode: requested_mode,
            };

            self._state
                .lock()
                .expect("AgentFS provider state poisoned")
                .sessions
                .insert(cleanup_token.clone(), session);

            return Ok(PreparedWorkspace {
                exec_path: workspace_path,
                working_copy: requested_mode,
                provider: SnapshotProviderKind::AgentFs,
                cleanup_token,
            });
        }

        #[cfg(not(all(feature = "agentfs", any(target_os = "macos", target_os = "linux"))))]
        {
            let _ = (snap, mode);
            Err(Error::provider(
                "AgentFS provider is not compiled for this platform",
            ))
        }
    }

    #[allow(clippy::needless_return)]
    fn list_snapshots(&self, directory: &Path) -> Result<Vec<SnapshotInfo>> {
        #[cfg(all(feature = "agentfs", target_os = "macos"))]
        {
            let (harness, cleanup_token, branch_id) = {
                let state_guard = self._state.lock().expect("AgentFS provider state poisoned");
                let session = state_guard
                    .sessions
                    .values()
                    .find(|session| session.workspace_path == directory);
                let session = match session {
                    Some(s) => s,
                    None => {
                        return Err(Error::provider(format!(
                            "No active AgentFS session for repository {}",
                            directory.display()
                        )));
                    }
                };
                (
                    session.harness.clone(),
                    session.cleanup_token.clone(),
                    session.branch_id.clone(),
                )
            };

            let snapshots = with_agentfs_client(&harness, |client| client.snapshot_list())?;

            let results = snapshots
                .into_iter()
                .map(|record| SnapshotInfo {
                    snapshot: SnapshotRef {
                        id: record.id.clone(),
                        label: record.name.clone(),
                        provider: SnapshotProviderKind::AgentFs,
                        meta: {
                            let mut meta = HashMap::new();
                            meta.insert(META_SESSION_TOKEN.into(), cleanup_token.clone());
                            meta.insert(META_BRANCH_ID.into(), branch_id.clone());
                            meta.insert(META_SNAPSHOT_ID.into(), record.id.clone());
                            meta
                        },
                    },
                    created_at: 0,
                    session_id: None,
                })
                .collect();

            Ok(results)
        }

        #[cfg(all(feature = "agentfs", target_os = "linux"))]
        {
            let (control, cleanup_token, branch_id) = {
                let state_guard = self._state.lock().expect("AgentFS provider state poisoned");
                let session = state_guard
                    .sessions
                    .values()
                    .find(|session| session.workspace_path == directory)
                    .ok_or_else(|| {
                        Error::provider(format!(
                            "No active AgentFS session for repository {}",
                            directory.display()
                        ))
                    })?;
                (
                    session.control.clone(),
                    session.cleanup_token.clone(),
                    session.branch_id.clone(),
                )
            };

            let snapshots = control.snapshot_list()?;
            let results = snapshots
                .into_iter()
                .map(|record| SnapshotInfo {
                    snapshot: SnapshotRef {
                        id: record.id.clone(),
                        label: record.label.clone(),
                        provider: SnapshotProviderKind::AgentFs,
                        meta: {
                            let mut meta = HashMap::new();
                            meta.insert(META_SESSION_TOKEN.into(), cleanup_token.clone());
                            meta.insert(META_BRANCH_ID.into(), branch_id.clone());
                            meta.insert(META_SNAPSHOT_ID.into(), record.id);
                            meta
                        },
                    },
                    created_at: 0,
                    session_id: None,
                })
                .collect();
            return Ok(results);
        }

        #[cfg(not(all(feature = "agentfs", any(target_os = "macos", target_os = "linux"))))]
        {
            let _ = directory;
            Err(Error::provider(
                "AgentFS provider is not compiled for this platform",
            ))
        }
    }

    fn cleanup(&self, token: &str) -> Result<()> {
        #[cfg(all(feature = "agentfs", target_os = "macos"))]
        {
            let session = {
                let mut guard = self._state.lock().expect("AgentFS provider state poisoned");
                let session = guard.sessions.remove(token);
                if guard.sessions.is_empty() {
                    guard.harness = None;
                    guard.harness_repo = None;
                    guard.base_snapshot_id = None;
                }
                session
            };

            if let Some(session) = session {
                session.release_exports()?;
            }

            Ok(())
        }

        #[cfg(all(feature = "agentfs", target_os = "linux"))]
        {
            // F18: Enhanced cleanup with branch deletion for storage reclamation.
            // When a sandbox session ends, we:
            // 1. Remove the session from our internal state
            // 2. Attempt to delete the branch to reclaim storage
            //
            // The bind mount in the sandbox's mount namespace is automatically
            // cleaned up when the namespace is destroyed. This cleanup handles
            // the AgentFS-side resources.
            let session = self
                ._state
                .lock()
                .expect("AgentFS provider state poisoned")
                .sessions
                .remove(token);

            if let Some(session) = session {
                // Attempt to delete the branch. This may fail if the branch doesn't exist
                // (e.g., daemon restarted) or if there are still bound processes.
                // We log but don't fail on error since the mount namespace cleanup is
                // the primary isolation mechanism.
                if let Err(err) = session.control.branch_delete(&session.branch_id) {
                    tracing::debug!(
                        branch_id = %session.branch_id,
                        error = %err,
                        "Failed to delete AgentFS branch during cleanup (non-fatal)"
                    );
                } else {
                    tracing::debug!(
                        branch_id = %session.branch_id,
                        "Successfully deleted AgentFS branch during cleanup"
                    );
                }
            }

            Ok(())
        }

        #[cfg(not(all(feature = "agentfs", any(target_os = "macos", target_os = "linux"))))]
        {
            let _ = token;
            Ok(())
        }
    }
}

impl AgentFsProvider {
    /// Common AgentFS workspace preparation logic
    #[cfg(all(feature = "agentfs", target_os = "macos"))]
    fn prepare_agentfs_workspace(
        &self,
        harness: runtime::AgentFsHarness,
        repo: &Path,
        requested_mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        let workspace_path =
            harness.workspace_path().map_err(|e| Error::provider(e.to_string()))?;

        // Create a single base snapshot per provider session and branch from it for each
        // workspace. This avoids concurrent snapshot_create calls (expensive and flaky on macOS)
        // and ensures all workspaces share the same base state.
        let base_snapshot_id = {
            let mut state_guard = self._state.lock().expect("AgentFS provider state poisoned");
            if let Some(snapshot_id) = state_guard.base_snapshot_id.as_ref() {
                snapshot_id.clone()
            } else {
                let snapshot =
                    with_agentfs_client(&harness, |client| client.snapshot_create(None))?;
                state_guard.base_snapshot_id = Some(snapshot.id.clone());
                snapshot.id
            }
        };
        let branch_name = generate_unique_id();
        let branch = with_agentfs_client(&harness, |client| {
            client.branch_create(&base_snapshot_id, Some(branch_name.clone()))
        })?;

        // Bind the current process so in-process interpose uses the correct branch.
        let pid = std::process::id();
        with_agentfs_client(&harness, |client| client.branch_bind(&branch.id, Some(pid)))?;

        let cleanup_token = format!("agentfs:{}:{}", branch.id, generate_unique_id());
        let session = AgentFsSession {
            harness: harness.clone(),
            cleanup_token: cleanup_token.clone(),
            workspace_path: workspace_path.clone(),
            source_repo: repo.to_path_buf(),
            branch_id: branch.id.clone(),
            current_snapshot: Mutex::new(Some(base_snapshot_id.clone())),
            mode: requested_mode,
            readonly_exports: Vec::new(),
        };

        // Set the branch ID environment variable so interposition binds processes to this branch
        harness.set_branch_id_env(&branch.id);

        self._state
            .lock()
            .expect("AgentFS provider state poisoned")
            .sessions
            .insert(cleanup_token.clone(), session);

        tracing::info!(
            target: "ah::sandbox::agentfs",
            socket_env = ?std::env::var("AGENTFS_INTERPOSE_SOCKET"),
            runtime_env = ?std::env::var("AGENTFS_INTERPOSE_RUNTIME_DIR"),
            branch_env = ?std::env::var("AGENTFS_BRANCH_ID"),
            "AgentFS workspace env after preparation"
        );

        // Note: We no longer create a symlink from a workspace-local path to the actual socket.
        // macOS has a 104-character limit on Unix domain socket paths, and workspace-local
        // paths like `.agentfs-runtime/agentfs.sock` often exceed this limit. The actual
        // daemon socket path (e.g., in /var/folders/...) is preserved directly.

        tracing::info!(
            provider = "AgentFS",
            mode = ?requested_mode,
            branch_id = %branch.id,
            "Successfully prepared AgentFS workspace"
        );

        Ok(PreparedWorkspace {
            exec_path: workspace_path,
            working_copy: requested_mode,
            provider: SnapshotProviderKind::AgentFs,
            cleanup_token,
        })
    }

    /// Prepare a writable workspace using an existing AgentFS daemon socket
    pub fn prepare_writable_workspace_with_socket(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
        socket_path: &Path,
    ) -> Result<PreparedWorkspace> {
        if !Self::experimental_flag_enabled() {
            return Err(Error::provider(
                "AgentFS provider is experimental; set AH_ENABLE_AGENTFS_PROVIDER=1 to enable it",
            ));
        }

        if !repo.exists() {
            tracing::debug!(
                repo = %repo.display(),
                "AgentFS prepare_writable_workspace_with_socket: repository path missing"
            );
            return Err(Error::provider(format!(
                "AgentFS repository path does not exist: {}",
                repo.display()
            )));
        }
        if !repo.is_dir() {
            tracing::debug!(
                repo = %repo.display(),
                "AgentFS prepare_writable_workspace_with_socket: repository path not a directory"
            );
            return Err(Error::provider(format!(
                "AgentFS repository path is not a directory: {}",
                repo.display()
            )));
        }

        match self.platform {
            PlatformSupport::Supported => {}
            PlatformSupport::Unsupported(reason) => {
                return Err(Error::provider(reason));
            }
        }

        #[cfg(all(feature = "agentfs", target_os = "macos"))]
        {
            let requested_mode = match mode {
                WorkingCopyMode::Auto | WorkingCopyMode::CowOverlay => WorkingCopyMode::CowOverlay,
                other => return Self::unsupported_mode(other),
            };

            let harness = runtime::AgentFsHarness::connect_to_socket(socket_path, repo, None)
                .map_err(|e| Error::provider(e.to_string()))?;

            let workspace = self.prepare_agentfs_workspace(harness, repo, requested_mode)?;

            tracing::info!(
                agentfs_socket = %socket_path.display(),
                "Successfully prepared AgentFS workspace with existing daemon"
            );

            Ok(workspace)
        }

        #[cfg(all(feature = "agentfs", target_os = "linux"))]
        {
            let requested_mode = match mode {
                WorkingCopyMode::Auto | WorkingCopyMode::CowOverlay => WorkingCopyMode::CowOverlay,
                other => return Self::unsupported_mode(other),
            };

            // Create workspace from explicit socket path (for external workspaces outside FUSE mount)
            let workspace = fuse::FuseWorkspace::from_socket(socket_path, repo)?;
            let control = workspace.control.clone();

            // Create new snapshot and branch
            let snapshot = control.snapshot_create(None)?;
            let branch_name = format!("branch-{}", generate_unique_id());
            let branch = control.branch_create(&snapshot.id, Some(&branch_name))?;
            control.branch_bind(&branch.id, Some(std::process::id()))?;

            let cleanup_token = format!("agentfs:{}:{}", branch.id, generate_unique_id());
            let session = FuseSession {
                control,
                cleanup_token: cleanup_token.clone(),
                workspace_path: workspace.workspace_path.clone(),
                mount_root: workspace.mount_root.clone(),
                branch_id: branch.id.clone(),
                current_snapshot: Mutex::new(Some(snapshot.id)),
                mode: requested_mode,
            };

            self._state
                .lock()
                .expect("AgentFS provider state poisoned")
                .sessions
                .insert(cleanup_token.clone(), session);

            tracing::info!(
                agentfs_socket = %socket_path.display(),
                workspace_path = %workspace.workspace_path.display(),
                mount_root = %workspace.mount_root.display(),
                branch_id = %branch.id,
                "Successfully prepared AgentFS workspace with existing daemon (Linux)"
            );

            // F18: Return the FUSE mount root as exec_path, NOT the external workspace path.
            // This signals to the sandbox CLI that workspace_path != exec_path, which triggers
            // the bind-mount configuration for filesystem isolation.
            // The sandbox will then bind-mount the FUSE view to the original workspace path.
            Ok(PreparedWorkspace {
                exec_path: workspace.mount_root,
                working_copy: requested_mode,
                provider: SnapshotProviderKind::AgentFs,
                cleanup_token,
            })
        }

        #[cfg(not(any(
            all(feature = "agentfs", target_os = "macos"),
            all(feature = "agentfs", target_os = "linux")
        )))]
        {
            let _ = repo;
            let _ = mode;
            let _ = socket_path;
            Err(Error::provider(
                "AgentFS provider not available on this platform",
            ))
        }
    }
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
#[derive(Default)]
struct AgentFsState {
    sessions: HashMap<String, AgentFsSession>,
    harness: Option<runtime::AgentFsHarness>,
    harness_repo: Option<PathBuf>,
    base_snapshot_id: Option<String>,
}

#[cfg(all(feature = "agentfs", target_os = "linux"))]
#[derive(Default)]
struct AgentFsState {
    sessions: HashMap<String, FuseSession>,
}

#[cfg(not(all(feature = "agentfs", any(target_os = "macos", target_os = "linux"))))]
#[derive(Default)]
struct AgentFsState {}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
struct AgentFsSession {
    harness: runtime::AgentFsHarness,
    cleanup_token: String,
    workspace_path: PathBuf,
    source_repo: PathBuf,
    branch_id: String,
    current_snapshot: Mutex<Option<String>>,
    mode: WorkingCopyMode,
    readonly_exports: Vec<ReadonlyExport>,
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
enum ReadonlyExport {
    Daemon { cleanup_token: String },
    Local { _temp_dir: tempfile::TempDir },
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
fn copy_workspace_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    fn is_ignorable(err: &std::io::Error) -> bool {
        matches!(
            err.kind(),
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound
        )
    }

    fn copy_entry(src: &Path, dst: &Path) -> std::io::Result<()> {
        let metadata = match std::fs::symlink_metadata(src) {
            Ok(metadata) => metadata,
            Err(err) if is_ignorable(&err) => return Ok(()),
            Err(err) => return Err(err),
        };
        let file_type = metadata.file_type();

        if file_type.is_symlink() {
            let target = match std::fs::read_link(src) {
                Ok(target) => target,
                Err(err) if is_ignorable(&err) => return Ok(()),
                Err(err) => return Err(err),
            };
            #[cfg(unix)]
            {
                if let Err(err) = std::os::unix::fs::symlink(&target, dst) {
                    if is_ignorable(&err) {
                        return Ok(());
                    }
                    return Err(err);
                }
            }
            #[cfg(not(unix))]
            {
                let _ = target;
            }
            return Ok(());
        }

        if file_type.is_dir() {
            if let Err(err) = std::fs::create_dir_all(dst) {
                if is_ignorable(&err) {
                    return Ok(());
                }
                return Err(err);
            }
            let entries = match std::fs::read_dir(src) {
                Ok(entries) => entries,
                Err(err) if is_ignorable(&err) => return Ok(()),
                Err(err) => return Err(err),
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(err) if is_ignorable(&err) => continue,
                    Err(err) => return Err(err),
                };
                let child_src = entry.path();
                let child_dst = dst.join(entry.file_name());
                if let Err(err) = copy_entry(&child_src, &child_dst) {
                    if is_ignorable(&err) {
                        continue;
                    }
                    return Err(err);
                }
            }
            return Ok(());
        }

        if let Some(parent) = dst.parent() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                if is_ignorable(&err) {
                    return Ok(());
                }
                return Err(err);
            }
        }

        if let Err(err) = std::fs::copy(src, dst) {
            if is_ignorable(&err) {
                return Ok(());
            }
            return Err(err);
        }

        Ok(())
    }

    copy_entry(src, dst)
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
fn is_transient_agentfs_error(err: &anyhow::Error) -> bool {
    let msg = err.to_string().to_lowercase();
    msg.contains("failed to read agentfs response length")
        || msg.contains("failed to read agentfs response payload")
        || msg.contains("broken pipe")
        || msg.contains("connection reset")
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
fn with_agentfs_client<T, F>(harness: &runtime::AgentFsHarness, mut op: F) -> Result<T>
where
    F: FnMut(&mut agentfs_client::AgentFsClient) -> anyhow::Result<T>,
{
    let mut attempts = 0;
    loop {
        let mut client = harness.connect().map_err(|e| Error::provider(e.to_string()))?;
        match op(&mut client) {
            Ok(result) => return Ok(result),
            Err(err) => {
                if attempts < 1 && is_transient_agentfs_error(&err) {
                    attempts += 1;
                    tracing::warn!(
                        error = %err,
                        "AgentFS request failed; retrying with new connection"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }
                return Err(Error::provider(err.to_string()));
            }
        }
    }
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
impl AgentFsSession {
    fn release_exports(&self) -> Result<()> {
        if self.readonly_exports.is_empty() {
            return Ok(());
        }

        let mut client = self.harness.connect().map_err(|e| Error::provider(e.to_string()))?;

        for export in &self.readonly_exports {
            if let ReadonlyExport::Daemon { cleanup_token } = export {
                client
                    .snapshot_export_release(cleanup_token)
                    .map_err(|e| Error::provider(e.to_string()))?;
            }
        }

        Ok(())
    }
}

#[cfg(all(feature = "agentfs", target_os = "linux"))]
mod fuse {
    use super::*;
    use agentfs_proto::{Request, Response};
    use ssz::{Decode, Encode};
    use std::env;
    use std::fs::OpenOptions;
    use std::io;
    use std::os::fd::AsRawFd;

    const AGENTFS_IOCTL_CMD: libc::c_ulong = 0xD000_4146;

    #[derive(Clone)]
    pub struct ControlClient {
        control_path: PathBuf,
    }

    #[derive(Clone)]
    pub struct FuseWorkspace {
        pub control: ControlClient,
        pub workspace_path: PathBuf,
        pub mount_root: PathBuf,
    }

    #[derive(Clone)]
    pub struct SnapshotRecord {
        pub id: String,
        pub label: Option<String>,
    }

    #[derive(Clone)]
    pub struct BranchRecord {
        pub id: String,
        #[allow(dead_code)]
        pub label: Option<String>,
    }

    impl FuseWorkspace {
        pub fn discover(repo: &Path) -> Result<Self> {
            let absolute = if repo.is_absolute() {
                repo.to_path_buf()
            } else {
                env::current_dir()
                    .map_err(|err| {
                        Error::provider(format!(
                            "failed to resolve working directory while probing {}: {}",
                            repo.display(),
                            err
                        ))
                    })?
                    .join(repo)
            };
            let workspace_path = repo.canonicalize().unwrap_or(absolute);

            let mut cursor = workspace_path.as_path();
            loop {
                let control_path = cursor.join(".agentfs").join("control");
                if control_path.exists() {
                    let control = ControlClient::new(control_path)?;
                    return Ok(Self {
                        control,
                        workspace_path: workspace_path.clone(),
                        mount_root: cursor.to_path_buf(),
                    });
                }

                cursor = match cursor.parent() {
                    Some(parent) => parent,
                    None => {
                        return Err(Error::provider(format!(
                            "AgentFS control file not found while probing {}. Ensure the path resides inside the mounted filesystem.",
                            repo.display()
                        )));
                    }
                };
            }
        }

        /// Create a FuseWorkspace from an explicit socket path and external workspace path.
        /// This is used when the workspace is outside the FUSE mount (for bind-mount scenarios).
        /// The socket_path should point to the control file (e.g., `$XDG_RUNTIME_DIR/agentfs/.agentfs/control`).
        pub fn from_socket(socket_path: &Path, workspace_path: &Path) -> Result<Self> {
            let control = ControlClient::new(socket_path.to_path_buf())?;

            // Derive mount_root from socket_path: /path/to/mount/.agentfs/control -> /path/to/mount
            let mount_root = socket_path
                .parent() // .agentfs
                .and_then(|p| p.parent()) // mount root
                .ok_or_else(|| {
                    Error::provider(format!(
                        "Invalid socket path structure: {}",
                        socket_path.display()
                    ))
                })?
                .to_path_buf();

            let absolute_workspace = if workspace_path.is_absolute() {
                workspace_path.to_path_buf()
            } else {
                env::current_dir()
                    .map_err(|err| {
                        Error::provider(format!("failed to resolve working directory: {}", err))
                    })?
                    .join(workspace_path)
            };

            Ok(Self {
                control,
                workspace_path: absolute_workspace,
                mount_root,
            })
        }
    }

    impl ControlClient {
        fn new(control_path: PathBuf) -> Result<Self> {
            if !control_path.exists() {
                return Err(Error::provider(format!(
                    "AgentFS control file missing at {}",
                    control_path.display()
                )));
            }
            Ok(Self { control_path })
        }

        fn send_request(&self, request: Request) -> Result<Response> {
            // The ioctl uses a fixed 4096-byte buffer for both request and response.
            // The request is written at the start, and the response overwrites it.
            const IOCTL_BUFFER_SIZE: usize = 4096;

            let payload = request.as_ssz_bytes();
            if payload.len() + 4 > IOCTL_BUFFER_SIZE {
                return Err(Error::provider(format!(
                    "AgentFS control request too large ({} bytes)",
                    payload.len()
                )));
            }

            let mut frame = Vec::with_capacity(IOCTL_BUFFER_SIZE);
            frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            frame.extend_from_slice(&payload);
            frame.resize(IOCTL_BUFFER_SIZE, 0); // Ensure buffer is large enough for response

            let file = OpenOptions::new().read(true).write(true).open(&self.control_path).map_err(
                |err| {
                    Error::provider(format!(
                        "failed to open AgentFS control file {}: {}",
                        self.control_path.display(),
                        err
                    ))
                },
            )?;
            let fd = file.as_raw_fd();
            let result = unsafe {
                libc::ioctl(
                    fd,
                    AGENTFS_IOCTL_CMD,
                    frame.as_mut_ptr() as *mut libc::c_void,
                )
            };
            drop(file);

            if result < 0 {
                return Err(Error::provider(format!(
                    "AgentFS ioctl failed for {}: {}",
                    self.control_path.display(),
                    io::Error::last_os_error()
                )));
            }

            if frame.len() < 4 {
                return Err(Error::provider(
                    "AgentFS control response truncated".to_string(),
                ));
            }
            let mut len_bytes = [0u8; 4];
            len_bytes.copy_from_slice(&frame[..4]);
            let resp_len = u32::from_le_bytes(len_bytes) as usize;
            if resp_len == 0 || 4 + resp_len > frame.len() {
                return Err(Error::provider(format!(
                    "invalid AgentFS control response length {}",
                    resp_len
                )));
            }

            let response = Response::from_ssz_bytes(&frame[4..4 + resp_len]).map_err(|err| {
                Error::provider(format!(
                    "failed to decode AgentFS control response: {:?}",
                    err
                ))
            })?;

            if let Response::Error(err) = &response {
                return Err(Error::provider(format!(
                    "AgentFS control error: {} (errno={})",
                    String::from_utf8_lossy(&err.error),
                    err.code.unwrap_or_default()
                )));
            }

            Ok(response)
        }

        pub fn snapshot_create(&self, label: Option<&str>) -> Result<SnapshotRecord> {
            let request = Request::snapshot_create(label.map(|s| s.to_string()));
            match self.send_request(request)? {
                Response::SnapshotCreate(resp) => Ok(SnapshotRecord {
                    id: utf8_from_vec(resp.snapshot.id)?,
                    label: resp.snapshot.name.map(utf8_from_vec).transpose()?,
                }),
                other => Err(Error::provider(format!(
                    "unexpected response to snapshot_create: {:?}",
                    other
                ))),
            }
        }

        pub fn branch_create(&self, from: &str, name: Option<&str>) -> Result<BranchRecord> {
            let request =
                Request::branch_create(from.to_string(), name.map(|value| value.to_string()));
            match self.send_request(request)? {
                Response::BranchCreate(resp) => Ok(BranchRecord {
                    id: utf8_from_vec(resp.branch.id)?,
                    label: resp.branch.name.map(utf8_from_vec).transpose()?,
                }),
                other => Err(Error::provider(format!(
                    "unexpected response to branch_create: {:?}",
                    other
                ))),
            }
        }

        pub fn branch_bind(&self, branch: &str, pid: Option<u32>) -> Result<()> {
            let request = Request::branch_bind(branch.to_string(), pid);
            match self.send_request(request)? {
                Response::BranchBind(_) => Ok(()),
                other => Err(Error::provider(format!(
                    "unexpected response to branch_bind: {:?}",
                    other
                ))),
            }
        }

        /// Delete a branch and reclaim its storage.
        ///
        /// This is used during cleanup after a sandbox session ends. The branch must
        /// not have any bound processes (they should be unbound first or will fail
        /// with EBUSY), unless `force` is set.
        ///
        /// # F18: Branch Cleanup
        /// This is part of the bind-mount approach for AgentFS isolation. When a sandbox
        /// exits, its mount namespace is destroyed (taking the bind mount with it).
        /// This method is then called to delete the branch and reclaim storage.
        pub fn branch_delete(&self, branch: &str) -> Result<()> {
            // Don't force deletion - require processes to be unbound first
            let request = Request::branch_delete(branch.to_string(), false);
            match self.send_request(request)? {
                Response::BranchDelete(_) => Ok(()),
                other => Err(Error::provider(format!(
                    "unexpected response to branch_delete: {:?}",
                    other
                ))),
            }
        }

        /// Unbind the current process from whatever branch it's bound to.
        ///
        /// This is used before branch deletion to ensure no processes are bound to
        /// the branch. Note: The current protocol only supports unbinding by PID,
        /// not by branch ID. The caller should track which processes are bound.
        ///
        /// # F18: Branch Cleanup
        /// Part of the cleanup sequence for AgentFS sandbox sessions.
        #[allow(dead_code)] // Reserved for future use in cleanup
        pub fn branch_unbind(&self, pid: Option<u32>) -> Result<()> {
            let request = Request::branch_unbind(pid);
            match self.send_request(request)? {
                Response::BranchUnbind(_) => Ok(()),
                other => Err(Error::provider(format!(
                    "unexpected response to branch_unbind: {:?}",
                    other
                ))),
            }
        }

        pub fn snapshot_list(&self) -> Result<Vec<SnapshotRecord>> {
            match self.send_request(Request::snapshot_list())? {
                Response::SnapshotList(resp) => resp
                    .snapshots
                    .into_iter()
                    .map(|info| {
                        Ok(SnapshotRecord {
                            id: utf8_from_vec(info.id)?,
                            label: info.name.map(utf8_from_vec).transpose()?,
                        })
                    })
                    .collect(),
                other => Err(Error::provider(format!(
                    "unexpected response to snapshot_list: {:?}",
                    other
                ))),
            }
        }
    }

    fn utf8_from_vec(bytes: Vec<u8>) -> Result<String> {
        String::from_utf8(bytes).map_err(|err| {
            Error::provider(format!(
                "invalid UTF-8 returned by AgentFS control plane: {}",
                err
            ))
        })
    }
}

#[cfg(all(feature = "agentfs", target_os = "linux"))]
struct FuseSession {
    control: fuse::ControlClient,
    cleanup_token: String,
    workspace_path: PathBuf,
    mount_root: PathBuf,
    branch_id: String,
    current_snapshot: Mutex<Option<String>>,
    mode: WorkingCopyMode,
}

#[cfg(all(feature = "agentfs", target_os = "macos"))]
mod runtime {
    use super::*;
    use agentfs_client::{AgentFsClient, ClientConfig};
    use ah_fs_snapshots_daemon::client::{
        AgentfsInterposeMountHints, AgentfsInterposeMountRequest, DaemonClient,
    };
    use anyhow::{Context, Result, anyhow};
    use fslock::LockFile;
    use libc::{getegid, geteuid};
    use std::ffi::{CString, OsString};
    use std::path::{Path, PathBuf};
    use std::process::Child;
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    #[derive(Clone)]
    pub struct AgentFsHarness {
        inner: Arc<AgentFsHarnessInner>,
    }

    struct AgentFsHarnessInner {
        _temp_dir: Mutex<Option<TempDir>>,
        // Holds the process-wide AgentFS lock so no other test can reuse the daemon socket.
        _lock: Mutex<Option<LockFile>>,
        branch_id_set: Mutex<Option<OsString>>,
        socket_path: PathBuf,
        daemon: Mutex<Option<Child>>,
        workspace_path: PathBuf,
        source_repo: PathBuf,
        client_config: ClientConfig,
        previous_socket: Option<OsString>,
        previous_exe: Option<OsString>,
        previous_branch_id: Option<OsString>,
        previous_runtime_dir: Option<OsString>,
        previous_backstore_root: Option<OsString>,
        runtime_dir_set: Option<OsString>,
        backstore_root_set: Option<OsString>,
        exe_path: PathBuf,
    }

    impl Drop for AgentFsHarnessInner {
        fn drop(&mut self) {
            if let Ok(mut child_guard) = self.daemon.lock() {
                if let Some(mut child) = child_guard.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }

            let owns_runtime = self._temp_dir.lock().map(|guard| guard.is_some()).unwrap_or(false);

            if owns_runtime {
                if let Some(socket) = self.socket_path.to_str() {
                    let _ = std::fs::remove_file(socket);
                }
            }

            if let Ok(mut guard) = self._lock.lock() {
                if let Some(mut lock) = guard.take() {
                    let _ = lock.unlock();
                }
            }

            let current_socket = std::env::var_os("AGENTFS_INTERPOSE_SOCKET");
            let should_restore = current_socket
                .as_ref()
                .map(|val| val.as_os_str() == self.socket_path.as_os_str())
                .unwrap_or(false);

            if should_restore {
                match &self.previous_socket {
                    Some(prev) => std::env::set_var("AGENTFS_INTERPOSE_SOCKET", prev),
                    None => std::env::remove_var("AGENTFS_INTERPOSE_SOCKET"),
                }

                let current_exe_env = std::env::var_os("AGENTFS_INTERPOSE_EXE");
                let should_restore_exe = current_exe_env
                    .as_ref()
                    .map(|val| val.as_os_str() == self.exe_path.as_os_str())
                    .unwrap_or(false);
                if should_restore_exe {
                    match &self.previous_exe {
                        Some(prev) => std::env::set_var("AGENTFS_INTERPOSE_EXE", prev),
                        None => std::env::remove_var("AGENTFS_INTERPOSE_EXE"),
                    }
                }

                if let Some(set_dir) = &self.runtime_dir_set {
                    let current_runtime = std::env::var_os("AGENTFS_INTERPOSE_RUNTIME_DIR");
                    let should_restore_runtime = current_runtime
                        .as_ref()
                        .map(|val| val.as_os_str() == set_dir.as_os_str())
                        .unwrap_or(false);
                    if should_restore_runtime {
                        match &self.previous_runtime_dir {
                            Some(prev) => std::env::set_var("AGENTFS_INTERPOSE_RUNTIME_DIR", prev),
                            None => std::env::remove_var("AGENTFS_INTERPOSE_RUNTIME_DIR"),
                        }
                    }
                }

                if let Ok(guard) = self.branch_id_set.lock() {
                    if let Some(set_branch_id) = guard.as_ref() {
                        let current_branch_env = std::env::var_os("AGENTFS_BRANCH_ID");
                        let should_restore_branch = current_branch_env
                            .as_ref()
                            .map(|val| val.as_os_str() == set_branch_id.as_os_str())
                            .unwrap_or(false);
                        if should_restore_branch {
                            match &self.previous_branch_id {
                                Some(prev) => std::env::set_var("AGENTFS_BRANCH_ID", prev),
                                None => std::env::remove_var("AGENTFS_BRANCH_ID"),
                            }
                        }
                    }
                }

                if let Some(set_root) = &self.backstore_root_set {
                    let current_root = std::env::var_os("AGENTFS_BACKSTORE_ROOT");
                    let should_restore_root = current_root
                        .as_ref()
                        .map(|val| val.as_os_str() == set_root.as_os_str())
                        .unwrap_or(false);
                    if should_restore_root {
                        match &self.previous_backstore_root {
                            Some(prev) => std::env::set_var("AGENTFS_BACKSTORE_ROOT", prev),
                            None => std::env::remove_var("AGENTFS_BACKSTORE_ROOT"),
                        }
                    }
                }
            }
        }
    }

    impl AgentFsHarness {
        pub fn start(repo: &Path) -> Result<Self> {
            // Serialize harness startup to avoid concurrent interpose mounts clobbering the socket.
            static START_MUTEX: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
            let _start_guard = START_MUTEX
                .get_or_init(|| std::sync::Mutex::new(()))
                .lock()
                .map_err(|_| anyhow!("AgentFS start mutex poisoned"))?;

            let client = DaemonClient::new();
            let harness_lock = acquire_global_lock()?;
            let mut lock_slot = Some(harness_lock);
            let mut owned_runtime_dir: Option<tempfile::TempDir> = None;
            // Read hints for socket/runtime dir locations.
            // IMPORTANT: Only read the _HINT suffixed env vars, NOT the regular ones.
            // The regular env vars (AGENTFS_INTERPOSE_SOCKET, AGENTFS_INTERPOSE_RUNTIME_DIR)
            // are set by activate_interpose_env() after a successful mount. If we fall back
            // to reading them as hints, concurrent workers would pick them up and send
            // different hint signatures than the first worker, causing the daemon to
            // unnecessarily replace sessions and kill the running agentfs-daemon.
            let mut socket_hint = std::env::var_os("AGENTFS_INTERPOSE_SOCKET_HINT")
                .filter(|val| !val.is_empty())
                .map(|val| val.to_string_lossy().into_owned().into_bytes())
                .unwrap_or_default();
            let mut runtime_hint = std::env::var_os("AGENTFS_INTERPOSE_RUNTIME_DIR_HINT")
                .filter(|val| !val.is_empty())
                .map(|val| val.to_string_lossy().into_owned().into_bytes())
                .unwrap_or_default();

            let debug_harness = env_var_truthy("AH_AGENTFS_HARNESS_DEBUG");
            if debug_harness {
                tracing::info!(
                    "[agentfs-harness] start repo={} env_repo_root={}",
                    repo.display(),
                    std::env::var_os("AGENTFS_REPO_ROOT")
                        .as_ref()
                        .map(|val| val.to_string_lossy())
                        .unwrap_or_else(|| "<unset>".into())
                );
                tracing::info!(
                    "[agentfs-harness] start hints socket={} runtime={}",
                    String::from_utf8_lossy(&socket_hint),
                    String::from_utf8_lossy(&runtime_hint)
                );
            }

            let has_branch_id =
                std::env::var_os("AGENTFS_BRANCH_ID").filter(|val| !val.is_empty()).is_some();
            if !socket_hint.is_empty() || !runtime_hint.is_empty() {
                let env_repo_root =
                    std::env::var_os("AGENTFS_REPO_ROOT").filter(|val| !val.is_empty());

                // If we're already running under interposition (branch bound), then any inherited
                // socket/runtime hints refer to the current interpose mount. When starting a new
                // harness for a different repo (common in tests), always allocate a fresh runtime
                // directory so we don't accidentally reuse the benchmark harness daemon.
                if has_branch_id {
                    let same_repo =
                        env_repo_root.as_ref().is_some_and(|root| Path::new(root) == repo);
                    if !same_repo {
                        socket_hint.clear();
                        runtime_hint.clear();
                    }
                } else if let Some(env_repo_root) = env_repo_root.as_ref() {
                    if Path::new(env_repo_root) != repo {
                        socket_hint.clear();
                        runtime_hint.clear();
                    }
                }
            }

            if debug_harness {
                tracing::info!(
                    "[agentfs-harness] start hints after repo check socket={} runtime={}",
                    String::from_utf8_lossy(&socket_hint),
                    String::from_utf8_lossy(&runtime_hint)
                );
            }

            if socket_hint.is_empty() && runtime_hint.is_empty() {
                let temp_dir = tempfile::Builder::new()
                    .prefix("agentfs-driver-")
                    .tempdir()
                    .context("failed to create AgentFS runtime directory")?;
                let socket_path = temp_dir.path().join("agentfs.sock");
                socket_hint = socket_path.to_string_lossy().into_owned().into_bytes();
                runtime_hint = temp_dir.path().to_string_lossy().into_owned().into_bytes();
                owned_runtime_dir = Some(temp_dir);
            }

            let hints = if socket_hint.is_empty() && runtime_hint.is_empty() {
                None
            } else {
                Some(AgentfsInterposeMountHints {
                    socket_path: socket_hint.clone(),
                    runtime_dir: runtime_hint.clone(),
                })
            };

            let backstore_mode = std::env::var("AGENTFS_BACKSTORE_MODE")
                .ok()
                .filter(|val| !val.trim().is_empty())
                .unwrap_or_else(|| "HostFs".to_string());
            let backstore_root = std::env::var_os("AGENTFS_BACKSTORE_ROOT")
                .filter(|val| !val.is_empty())
                .map(|val| val.to_string_lossy().into_owned().into_bytes())
                .unwrap_or_default();
            let backstore_prefer_native_snapshots =
                env_var_truthy("AGENTFS_BACKSTORE_PREFER_NATIVE_SNAPSHOTS");

            let request = AgentfsInterposeMountRequest {
                repo_root: repo.to_string_lossy().into_owned().into_bytes(),
                uid: unsafe { geteuid() },
                gid: unsafe { getegid() },
                mount_timeout_ms: 15_000,
                backstore_mode: backstore_mode.into_bytes(),
                backstore_root,
                backstore_prefer_native_snapshots,
            };

            let status = match hints {
                Some(hints) => client
                    .mount_agentfs_interpose_with_hints(request.clone(), hints)
                    .map_err(|err| {
                        anyhow!("failed to launch AgentFS interpose daemon via supervisor: {err}")
                    })?,
                None => client.mount_agentfs_interpose(request.clone()).map_err(|err| {
                    anyhow!("failed to launch AgentFS interpose daemon via supervisor: {err}")
                })?,
            };
            let socket_path =
                PathBuf::from(String::from_utf8_lossy(&status.socket_path).into_owned());
            let runtime_dir_path =
                PathBuf::from(String::from_utf8_lossy(&status.runtime_dir).into_owned());

            if let Err(err) = wait_for_socket(&socket_path, Duration::from_secs(3)) {
                tracing::warn!(
                    socket = %socket_path.display(),
                    error = %err,
                    "AgentFS socket not visible yet; continuing with connect retries"
                );
            }

            // Allow up to ~30s for heavily loaded environments (300 * 100ms sleeps).
            // Use activate_env=false during retries to avoid activating the interpose
            // shim before the daemon is fully ready. This prevents the shim from
            // intercepting syscalls and sending requests to a daemon that isn't ready,
            // which would cause "broken pipe" errors.
            const MAX_ATTEMPTS: usize = 300;
            let mut attempts = 0;
            let harness = loop {
                match Self::connect_to_socket_impl(
                    &socket_path,
                    repo,
                    Some(&runtime_dir_path),
                    false,
                ) {
                    Ok(handle) => break handle,
                    Err(err) => {
                        attempts += 1;
                        if attempts >= MAX_ATTEMPTS {
                            return Err(anyhow!(
                                "failed to connect to managed AgentFS daemon after retries (socket {}): {}",
                                socket_path.display(),
                                err
                            ));
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            };

            // Now that we've confirmed the daemon is ready and accepting connections,
            // activate the interpose environment variables and trigger reconnect.
            harness.activate_interpose_env();

            if let Some(temp_dir) = owned_runtime_dir {
                if let Ok(mut guard) = harness.inner._temp_dir.lock() {
                    *guard = Some(temp_dir);
                }
            }

            if let Some(lock) = lock_slot.take() {
                if let Ok(mut guard) = harness.inner._lock.lock() {
                    *guard = Some(lock);
                }
            }

            Ok(harness)
        }

        /// Connect to an existing AgentFS daemon at the specified socket path.
        ///
        /// When `activate_env` is false, the connection is tested but environment variables
        /// are not set. This is used during the retry loop in `start()` to avoid activating
        /// the interpose shim before the daemon is fully ready.
        pub fn connect_to_socket(
            socket_path: &Path,
            repo: &Path,
            runtime_dir: Option<&Path>,
        ) -> Result<Self> {
            Self::connect_to_socket_impl(socket_path, repo, runtime_dir, true)
        }

        /// Internal implementation that controls whether to activate env vars.
        fn connect_to_socket_impl(
            socket_path: &Path,
            repo: &Path,
            runtime_dir: Option<&Path>,
            activate_env: bool,
        ) -> Result<Self> {
            let previous_socket = std::env::var_os("AGENTFS_INTERPOSE_SOCKET");
            let previous_exe = std::env::var_os("AGENTFS_INTERPOSE_EXE");
            let previous_branch_id = std::env::var_os("AGENTFS_BRANCH_ID");
            let previous_runtime_dir = std::env::var_os("AGENTFS_INTERPOSE_RUNTIME_DIR");
            let previous_backstore_root = std::env::var_os("AGENTFS_BACKSTORE_ROOT");

            let client_config =
                ClientConfig::builder("ah-fs-snapshots-provider", env!("CARGO_PKG_VERSION"))
                    .feature("control-plane-only")
                    .build()
                    .context("failed to construct AgentFS client configuration")?;

            // Test the connection
            let _client = AgentFsClient::connect(socket_path, &client_config)
                .map_err(|err| {
                    tracing::warn!(
                        socket = %socket_path.display(),
                        error = %err,
                        "AgentFS harness could not connect to daemon socket"
                    );
                    err
                })
                .context("failed to connect to existing AgentFS daemon")?;

            let current_exe =
                std::env::current_exe().context("failed to resolve current executable")?;

            let runtime_dir_set = runtime_dir
                .map(PathBuf::from)
                .or_else(|| socket_path.parent().map(PathBuf::from));
            let backstore_root_set =
                runtime_dir_set.as_ref().map(|dir| dir.join("backstore").into_os_string());

            // Only set environment variables and trigger reconnect when requested.
            // During the retry loop in start(), we skip this to avoid activating
            // the interpose shim before the daemon is fully ready.
            if activate_env {
                if let Some(dir) = runtime_dir_set.as_ref() {
                    std::env::set_var("AGENTFS_INTERPOSE_RUNTIME_DIR", dir);
                }
                std::env::set_var("AGENTFS_INTERPOSE_SOCKET", socket_path);
                std::env::set_var("AGENTFS_INTERPOSE_EXE", &current_exe);
                if std::env::var_os("AGENTFS_BACKSTORE_ROOT").is_none() {
                    if let Some(root) = backstore_root_set.as_ref() {
                        std::env::set_var("AGENTFS_BACKSTORE_ROOT", root);
                    }
                }
                trigger_interpose_reconnect();
                tracing::info!(
                    target: "ah::sandbox::agentfs",
                    socket = %socket_path.display(),
                    runtime_dir = ?runtime_dir_set,
                    "Configured AgentFS interpose env for existing daemon"
                );
            }

            Ok(Self {
                inner: Arc::new(AgentFsHarnessInner {
                    _temp_dir: Mutex::new(None), // No temp dir for existing daemon
                    branch_id_set: Mutex::new(None),
                    socket_path: socket_path.to_path_buf(),
                    daemon: Mutex::new(None), // No daemon process to manage
                    workspace_path: repo.to_path_buf(),
                    source_repo: repo.to_path_buf(),
                    client_config,
                    previous_socket,
                    previous_exe,
                    previous_branch_id,
                    previous_runtime_dir,
                    previous_backstore_root,
                    runtime_dir_set: runtime_dir_set.map(|p| p.into_os_string()),
                    backstore_root_set,
                    exe_path: current_exe,
                    _lock: Mutex::new(None),
                }),
            })
        }

        pub fn socket_path(&self) -> &Path {
            &self.inner.socket_path
        }

        /// Activate the interpose environment variables and trigger reconnect.
        ///
        /// This should be called after confirming the daemon is ready and accepting
        /// connections. It sets AGENTFS_INTERPOSE_SOCKET, AGENTFS_INTERPOSE_EXE, and
        /// optionally AGENTFS_INTERPOSE_RUNTIME_DIR, then triggers the shim to reconnect.
        pub fn activate_interpose_env(&self) {
            if let Some(dir) = self.inner.runtime_dir_set.as_ref() {
                std::env::set_var("AGENTFS_INTERPOSE_RUNTIME_DIR", dir);
            }
            std::env::set_var("AGENTFS_INTERPOSE_SOCKET", &self.inner.socket_path);
            std::env::set_var("AGENTFS_INTERPOSE_EXE", &self.inner.exe_path);
            if std::env::var_os("AGENTFS_BACKSTORE_ROOT").is_none() {
                if let Some(root) = self.inner.backstore_root_set.as_ref() {
                    std::env::set_var("AGENTFS_BACKSTORE_ROOT", root);
                }
            }
            trigger_interpose_reconnect();
            tracing::info!(
                target: "ah::sandbox::agentfs",
                socket = %self.inner.socket_path.display(),
                runtime_dir = ?self.inner.runtime_dir_set,
                "Activated AgentFS interpose env after confirming daemon ready"
            );
        }

        pub fn connect(&self) -> Result<AgentFsClient> {
            AgentFsClient::connect(self.socket_path(), &self.inner.client_config)
        }

        /// Set the branch ID environment variable for interposition
        pub fn set_branch_id_env(&self, branch_id: &str) {
            if let Ok(mut guard) = self.inner.branch_id_set.lock() {
                *guard = Some(OsString::from(branch_id));
            }
            std::env::set_var("AGENTFS_BRANCH_ID", branch_id);
        }

        pub fn workspace_path(&self) -> Result<PathBuf> {
            Ok(self.inner.workspace_path.clone())
        }

        #[allow(dead_code)]
        pub fn source_repo(&self) -> &Path {
            &self.inner.source_repo
        }
    }

    /// Serialize AgentFS harness usage across the entire test process.
    ///
    /// Multiple binaries (unit + integration tests) all speak to the same privileged daemon.
    /// Requiring a global lock prevents one test from tearing down the daemon socket while
    /// another is still waiting to connect, eliminating the flakiness we saw when `nextest`
    /// ran AgentFS scenarios in parallel across crates.
    fn acquire_global_lock() -> Result<LockFile> {
        let lock_root = std::env::var_os("AH_AGENTFS_LOCK_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let lock_path = if env_var_truthy("AH_AGENTFS_DISABLE_GLOBAL_LOCK") {
            lock_root.join(format!("agentfs-provider-{}.lock", generate_unique_id()))
        } else {
            lock_root.join("agentfs-provider.lock")
        };
        let mut lock = LockFile::open(&lock_path).with_context(|| {
            format!(
                "failed to open AgentFS global lock file at {}",
                lock_path.display()
            )
        })?;
        lock.lock().with_context(|| {
            format!(
                "failed to acquire AgentFS global lock at {}",
                lock_path.display()
            )
        })?;
        Ok(lock)
    }

    fn env_var_truthy(name: &str) -> bool {
        let value = match std::env::var(name) {
            Ok(value) => value,
            Err(_) => return false,
        };
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    }

    fn trigger_interpose_reconnect() {
        unsafe {
            tracing::debug!("AgentFsHarness: attempting to trigger interpose reconnect");
            let symbol = CString::new("agentfs_interpose_force_reconnect")
                .expect("CString conversion for reconnect symbol");
            let func_ptr = libc::dlsym(libc::RTLD_DEFAULT, symbol.as_ptr());
            if func_ptr.is_null() {
                tracing::warn!("AgentFsHarness: reconnect symbol not found in interpose shim");
                return;
            }
            let func: unsafe extern "C" fn() = std::mem::transmute(func_ptr);
            func();
        }
    }

    #[allow(dead_code)]
    fn wait_for_socket(path: &Path, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if path.exists() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(anyhow!(
            "socket {} not created within {:?}",
            path.display(),
            timeout
        ))
    }
}
