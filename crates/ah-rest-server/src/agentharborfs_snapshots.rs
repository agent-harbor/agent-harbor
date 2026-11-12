// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS-backed task-management snapshot service.

use crate::{
    config::ServerConfig,
    error::{ServerError, ServerResult},
};
use agentharborfs_cas::{BlobOrigin, BlobStore, CasError, DiskBlobStore};
use agentharborfs_core::{
    AgentHarborFsSnapshotIdentifier, AgentHarborFsSnapshotMetadata as CoreSnapshotMetadata,
    BranchId, FsConfig, FsCore, FsError, MaterializationMode, SnapshotId,
    config::{BackstoreMode, OverlayConfig},
};
use ah_process_output::ReliableOutput;
use ah_recorder::{
    AhrSnapshotPayload, AhrSnapshotPayloadReader, SnapshotBlobPayload, SnapshotPayloadWriter,
};
use ah_rest_api_contract::{
    AgentHarborFsAhrIncludeSnapshot, AgentHarborFsBranchDiffResponse, AgentHarborFsBranchInfo,
    AgentHarborFsBranchReference, AgentHarborFsBranchStatusResponse, AgentHarborFsFetchStatus,
    AgentHarborFsImportErrorEvidence, AgentHarborFsImportEvidence,
    AgentHarborFsImportMaterializationMode, AgentHarborFsManifestEntry,
    AgentHarborFsManifestEntryKind, AgentHarborFsManifestQuery, AgentHarborFsManifestResponse,
    AgentHarborFsMaterializationStatus, AgentHarborFsPrefetchRequest,
    AgentHarborFsPrefetchResponse, AgentHarborFsVerifiedBlobEvidence, BranchFsHeadMetadata,
    BranchFsMutationResponse, CreateAgentHarborFsImportRequest, CreateAgentHarborFsImportResponse,
    CreateAgentHarborFsShareRequest, CreateAgentHarborFsShareResponse,
    DeleteAgentHarborFsBranchResponse, DeleteAgentHarborFsImportResponse,
    DeleteAgentHarborFsShareResponse, DeleteSnapshotResponse, ListAgentHarborFsBranchesQuery,
    ListAgentHarborFsBranchesResponse, ListSnapshotsQuery, ListSnapshotsResponse,
    SnapshotDiffFileStat, SnapshotDiffResponse, SnapshotMetadata, SnapshotReference,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::Command,
    str::FromStr,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use url::Url;
use uuid::Uuid;

/// Inputs needed to create a task-management snapshot.
#[derive(Debug, Clone)]
pub struct CreateAgentHarborFsSnapshot {
    pub workspace_path: String,
    pub session_id: Option<String>,
    pub branch_id: Option<String>,
    pub name: Option<String>,
    pub org_id: Option<String>,
}

/// Inputs needed to create a task-management AgentHarborFS branch.
#[derive(Debug, Clone)]
pub struct CreateAgentHarborFsBranch {
    pub from_snapshot: String,
    pub session_id: Option<String>,
    pub name: Option<String>,
    pub workspace_path: Option<String>,
    pub org_id: Option<String>,
}

/// Persisted snapshot file bytes returned to the HTTP layer.
#[derive(Debug, Clone)]
pub struct AgentHarborFsFileContent {
    pub path: String,
    pub snapshot_id: String,
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub size_bytes: u64,
    pub binary: bool,
}

/// CAS blob bytes returned to the HTTP layer.
#[derive(Debug, Clone)]
pub struct AgentHarborFsBlobContent {
    pub algorithm: String,
    pub hash: String,
    pub bytes: Vec<u8>,
}

/// A snapshot-carrying AHR export plus HTTP response metadata.
#[derive(Debug, Clone)]
pub struct AgentHarborFsAhrExport {
    pub bytes: Vec<u8>,
    pub source_kind: String,
    pub source_id: String,
    pub snapshot_id: String,
    pub manifest_hash: String,
    pub include_snapshot: AgentHarborFsAhrIncludeSnapshot,
    pub carried_blobs: usize,
    pub carried_bytes: u64,
}

/// Production abstraction used by REST handlers.
pub trait AgentHarborFsSnapshotManager: Send + Sync {
    fn create_snapshot(
        &self,
        request: CreateAgentHarborFsSnapshot,
    ) -> ServerResult<SnapshotMetadata>;
    fn list_snapshots(&self, query: &ListSnapshotsQuery) -> ServerResult<ListSnapshotsResponse>;
    fn list_snapshots_for_tenant(
        &self,
        query: &ListSnapshotsQuery,
        org_id: &str,
        allow_unscoped: bool,
    ) -> ServerResult<ListSnapshotsResponse>;
    fn get_snapshot(&self, id: &str) -> ServerResult<SnapshotMetadata>;
    fn snapshot_tenant_id(&self, id: &str) -> ServerResult<Option<String>>;
    fn delete_snapshot(&self, id: &str) -> ServerResult<DeleteSnapshotResponse>;
    fn diff_snapshots(&self, id: &str, against: &str) -> ServerResult<SnapshotDiffResponse>;
    fn read_snapshot_file(&self, id: &str, path: &str) -> ServerResult<AgentHarborFsFileContent>;
    fn materialize_snapshot(&self, id: &str, target_path: &Path) -> ServerResult<SnapshotMetadata>;
    fn create_branch(
        &self,
        request: CreateAgentHarborFsBranch,
    ) -> ServerResult<AgentHarborFsBranchInfo>;
    fn list_branches(
        &self,
        query: &ListAgentHarborFsBranchesQuery,
    ) -> ServerResult<ListAgentHarborFsBranchesResponse>;
    fn list_branches_for_tenant(
        &self,
        query: &ListAgentHarborFsBranchesQuery,
        org_id: &str,
        allow_unscoped: bool,
    ) -> ServerResult<ListAgentHarborFsBranchesResponse>;
    fn get_branch(&self, id: &str) -> ServerResult<AgentHarborFsBranchInfo>;
    fn branch_tenant_id(&self, id: &str) -> ServerResult<Option<String>>;
    fn delete_branch(&self, id: &str) -> ServerResult<DeleteAgentHarborFsBranchResponse>;
    fn diff_branch(&self, id: &str) -> ServerResult<AgentHarborFsBranchDiffResponse>;
    fn read_branch_file(&self, id: &str, path: &str) -> ServerResult<AgentHarborFsFileContent>;
    fn write_branch_file(
        &self,
        id: &str,
        path: &str,
        bytes: Vec<u8>,
        expected_head: Option<&str>,
    ) -> ServerResult<BranchFsMutationResponse>;
    fn create_branch_directory(
        &self,
        id: &str,
        path: &str,
        expected_head: Option<&str>,
    ) -> ServerResult<BranchFsMutationResponse>;
    fn delete_branch_path(
        &self,
        id: &str,
        path: &str,
        expected_head: Option<&str>,
    ) -> ServerResult<BranchFsMutationResponse>;
    fn move_branch_path(
        &self,
        id: &str,
        from: &str,
        to: &str,
        overwrite: bool,
        expected_head: Option<&str>,
    ) -> ServerResult<BranchFsMutationResponse>;
    fn read_blob(&self, algorithm: &str, hash: &str) -> ServerResult<AgentHarborFsBlobContent>;
    fn blob_visible_to_tenant(
        &self,
        algorithm: &str,
        hash: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> ServerResult<bool>;
    fn branch_manifest(
        &self,
        id: &str,
        query: &AgentHarborFsManifestQuery,
    ) -> ServerResult<AgentHarborFsManifestResponse>;
    fn snapshot_manifest(
        &self,
        id: &str,
        query: &AgentHarborFsManifestQuery,
    ) -> ServerResult<AgentHarborFsManifestResponse>;
    fn branch_status(&self, id: &str) -> ServerResult<AgentHarborFsBranchStatusResponse>;
    fn create_import(
        &self,
        request: CreateAgentHarborFsImportRequest,
        org_id: Option<String>,
        allow_token_in_url: bool,
    ) -> ServerResult<CreateAgentHarborFsImportResponse>;
    fn create_import_from_ahr_payload(
        &self,
        payload: AhrSnapshotPayload,
        org_id: Option<String>,
    ) -> ServerResult<CreateAgentHarborFsImportResponse>;
    fn export_branch_ahr(
        &self,
        id: &str,
        include_snapshot: AgentHarborFsAhrIncludeSnapshot,
    ) -> ServerResult<AgentHarborFsAhrExport>;
    fn export_snapshot_ahr(
        &self,
        id: &str,
        include_snapshot: AgentHarborFsAhrIncludeSnapshot,
    ) -> ServerResult<AgentHarborFsAhrExport>;
    fn delete_import(
        &self,
        import_id: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> ServerResult<DeleteAgentHarborFsImportResponse>;
    fn prefetch_branch(
        &self,
        branch_id: &str,
        request: &AgentHarborFsPrefetchRequest,
    ) -> ServerResult<AgentHarborFsPrefetchResponse>;
    fn create_share(
        &self,
        request: CreateAgentHarborFsShareRequest,
        public_base_url: &Url,
        org_id: Option<String>,
        include_bearer_token_in_url: bool,
    ) -> ServerResult<CreateAgentHarborFsShareResponse>;
    fn revoke_share(
        &self,
        token_id: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> ServerResult<DeleteAgentHarborFsShareResponse>;
    fn authorize_share_manifest(
        &self,
        token: &str,
        source_kind: &str,
        source_id: &str,
    ) -> ServerResult<()>;
    fn authorize_share_blob(&self, token: &str, algorithm: &str, hash: &str) -> ServerResult<()>;
}

/// AgentHarborFS-backed implementation for task-management snapshots.
pub struct AgentHarborFsSnapshotService {
    storage_root: PathBuf,
    cas: DiskBlobStore,
    state: Mutex<SnapshotServiceState>,
    rendezvous_url: Option<Url>,
}

impl Drop for AgentHarborFsSnapshotService {
    fn drop(&mut self) {
        let imports = match self.state.get_mut() {
            Ok(state) => {
                state.imports_by_branch.clear();
                state.imports.drain().map(|(_, imported)| imported).collect::<Vec<_>>()
            }
            Err(poisoned) => {
                let state = poisoned.into_inner();
                state.imports_by_branch.clear();
                state.imports.drain().map(|(_, imported)| imported).collect::<Vec<_>>()
            }
        };

        for imported in imports {
            for hash in imported.runtime.manifest_blob_hashes() {
                if let Err(err) = self.cas.unpin_blob(&hash, &imported.import_id) {
                    tracing::debug!(
                        import_id = %imported.import_id,
                        hash = %hash,
                        error = %err,
                        "failed to unpin AgentHarborFS import blob during snapshot service shutdown"
                    );
                }
            }
            stop_import_mount(imported._mount_session, &imported.mount_path);
        }
    }
}

#[derive(Default)]
struct SnapshotServiceState {
    workspaces: HashMap<PathBuf, WorkspaceGraph>,
    records: HashMap<String, SnapshotRecord>,
    content_index: HashMap<String, Vec<String>>,
    branches: HashMap<String, BranchRecord>,
    imports: HashMap<String, ImportedBranch>,
    imports_by_branch: HashMap<String, String>,
    share_tokens_by_hash: HashMap<String, ShareTokenRecord>,
    share_token_hashes_by_id: HashMap<String, String>,
}

struct WorkspaceGraph {
    core: FsCore,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapshotRecord {
    local_id: String,
    content_id: String,
    algorithm: String,
    root_hash: String,
    size_bytes: u64,
    workspace_key: PathBuf,
    workspace_path: String,
    session_id: Option<String>,
    branch_id: Option<String>,
    name: Option<String>,
    #[serde(default)]
    org_id: Option<String>,
    created_at_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BranchRecord {
    local_id: String,
    workspace_key: PathBuf,
    workspace_path: String,
    session_id: Option<String>,
    name: Option<String>,
    #[serde(default)]
    org_id: Option<String>,
    base_snapshot_id: String,
    head_snapshot_id: String,
    created_at_unix_ms: u64,
    updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ShareScope {
    Branch,
    Snapshot,
}

impl ShareScope {
    fn parse(value: &str) -> ServerResult<Self> {
        match value {
            "branch" => Ok(Self::Branch),
            "snapshot" => Ok(Self::Snapshot),
            other => Err(ServerError::BadRequest(format!(
                "unsupported AgentHarborFS share scope '{other}'; expected 'branch' or 'snapshot'"
            ))),
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::Branch => "branch",
            Self::Snapshot => "snapshot",
        }
    }
}

#[derive(Debug, Clone)]
struct ShareTokenRecord {
    scope: ShareScope,
    identifier: String,
    org_id: Option<String>,
    expires_at_unix_ms: u64,
    revoked: bool,
}

struct PersistedSnapshotHash {
    content_id: String,
    algorithm: String,
    root_hash: String,
    size_bytes: u64,
}

enum BranchMutation {
    WriteFile {
        path: PathBuf,
        bytes: Vec<u8>,
    },
    CreateDirectory {
        path: PathBuf,
    },
    Delete {
        path: PathBuf,
    },
    Move {
        from: PathBuf,
        to: PathBuf,
        overwrite: bool,
    },
}

impl BranchMutation {
    fn operation(&self) -> &'static str {
        match self {
            Self::WriteFile { .. } => "writeFile",
            Self::CreateDirectory { .. } => "createDirectory",
            Self::Delete { .. } => "delete",
            Self::Move { .. } => "move",
        }
    }

    fn path(&self) -> String {
        match self {
            Self::WriteFile { path, .. }
            | Self::CreateDirectory { path }
            | Self::Delete { path } => display_posix_path(path),
            Self::Move { from, .. } => display_posix_path(from),
        }
    }

    fn destination_path(&self) -> Option<String> {
        match self {
            Self::Move { to, .. } => Some(display_posix_path(to)),
            _ => None,
        }
    }
}

/// An AHR payload import whose blobs are stored and whose runtime is built,
/// before its filesystem is mounted and it is registered
/// ([`AgentHarborFsSnapshotService::register_import`]).
struct PreparedImport {
    import_id: String,
    branch_id: String,
    org_id: Option<String>,
    mount_path: PathBuf,
    source_url: String,
    runtime: Arc<ImportedBranchRuntime>,
}

struct ImportedBranch {
    import_id: String,
    branch_id: String,
    org_id: Option<String>,
    mount_path: PathBuf,
    runtime: Arc<ImportedBranchRuntime>,
    _mount_session: ImportMountSession,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
enum ImportMountSession {
    #[cfg(agentharborfs_fuse)]
    Fuse(fuser::BackgroundSession),
    MaterializedDirectory,
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
struct ImportMountSession;

struct ImportedBranchRuntime {
    import_id: String,
    branch_id: String,
    source_base_url: Url,
    ahr_offline_source: bool,
    token: Option<String>,
    source_host_id: Option<String>,
    proxy_mode: Option<String>,
    manifest: AgentHarborFsManifestResponse,
    cas: DiskBlobStore,
    // Read only by the FUSE ImportedBranchFs (lookup/getattr); the materialization
    // fallback works off `manifest` directly, so this is dead when FUSE is off.
    #[cfg_attr(not(agentharborfs_fuse), allow(dead_code))]
    nodes: BTreeMap<u64, ImportedNode>,
    /// Which blobs of the shared store this import may read
    /// ([`ImportedBranchRuntime::fetch_verified_blob`]).
    blob_trust: Mutex<ImportBlobTrust>,
    blob_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    evidence: Mutex<ImportEvidenceState>,
}

/// Which blobs of the server's blob store an import may read as its own.
///
/// The store is content-addressed and shared: in a multi-tenant deployment it
/// holds every tenant's content, and an import's manifest is only its
/// importer's claim. A hash in it may name another tenant's content, so the
/// store's holding those bytes proves nothing about the importer
/// (`specs/Hosted-Tenant-Isolation.md` design rule 12).
enum ImportBlobTrust {
    /// A single-user deployment: everything in the store is the one user's,
    /// so a blob already present is reused rather than fetched again
    /// (Cross-Machine-Branch-Sharing.md, "Lazy blob fetch").
    SharedStore,
    /// A tenant's import reads only the blobs it holds: the ones its upload
    /// carried, and the ones it fetched from its source and verified.
    Possessed(BTreeSet<String>),
}

impl ImportBlobTrust {
    /// The trust for an import by `org_id` whose upload carried `carried`.
    fn for_import(org_id: Option<&str>, carried: BTreeSet<String>) -> Self {
        match org_id {
            None => Self::SharedStore,
            Some(_) => Self::Possessed(carried),
        }
    }
}

#[derive(Clone)]
struct ImportedNode {
    // `ino`/`parent` are read only by the FUSE ImportedBranchFs; dead when FUSE
    // is compiled out (macOS default). See build.rs `agentharborfs_fuse`.
    #[cfg_attr(not(agentharborfs_fuse), allow(dead_code))]
    ino: u64,
    #[cfg_attr(not(agentharborfs_fuse), allow(dead_code))]
    parent: u64,
    entry: Option<AgentHarborFsManifestEntry>,
    children: BTreeMap<String, u64>,
}

#[derive(Default)]
struct ImportEvidenceState {
    source_blob_requests: u64,
    local_blob_hits: u64,
    snapshot_index_entries: usize,
    snapshot_index_blob_reads: u64,
    verified_blobs: BTreeMap<String, AgentHarborFsVerifiedBlobEvidence>,
    errors: Vec<AgentHarborFsImportErrorEvidence>,
}

impl AgentHarborFsSnapshotService {
    pub fn new() -> Self {
        let storage_root = std::env::temp_dir()
            .join("agent-harbor-rest-snapshots")
            .join(format!("ephemeral-{}", Uuid::new_v4()));
        Self::new_with_storage_root(storage_root).unwrap_or_else(|err| {
            tracing::warn!(error = %err, "falling back to empty REST snapshot store");
            Self {
                storage_root: std::env::temp_dir().join("agent-harbor-rest-snapshots-fallback"),
                cas: DiskBlobStore::new(
                    std::env::temp_dir().join("agent-harbor-rest-snapshots-fallback").join("cas"),
                )
                .expect("fallback AgentHarborFS CAS store"),
                state: Mutex::new(SnapshotServiceState::default()),
                rendezvous_url: None,
            }
        })
    }

    pub fn for_config(config: &ServerConfig) -> ServerResult<Self> {
        Self::new_with_storage_root_and_rendezvous(
            Self::storage_root_for_config(config)?,
            config.rendezvous_url.as_deref(),
        )
    }

    pub fn new_with_storage_root(storage_root: PathBuf) -> ServerResult<Self> {
        Self::new_with_storage_root_and_rendezvous(storage_root, None)
    }

    pub fn new_with_storage_root_and_rendezvous(
        storage_root: PathBuf,
        rendezvous_url: Option<&str>,
    ) -> ServerResult<Self> {
        let state = SnapshotServiceState::load(&storage_root)?;
        let cas = DiskBlobStore::new(storage_root.join("cas"))
            .map_err(|err| ServerError::Internal(format!("failed to initialize CAS: {err}")))?;
        let rendezvous_url = rendezvous_url.map(parse_rendezvous_url).transpose()?;
        Ok(Self {
            storage_root,
            cas,
            state: Mutex::new(state),
            rendezvous_url,
        })
    }

    fn ensure_workspace_graph<'a>(
        &self,
        state: &'a mut SnapshotServiceState,
        workspace_key: &Path,
    ) -> ServerResult<&'a mut WorkspaceGraph> {
        if !state.workspaces.contains_key(workspace_key) {
            state.workspaces.insert(
                workspace_key.to_path_buf(),
                WorkspaceGraph::new(&self.storage_root, workspace_key)?,
            );
        }

        state.workspaces.get_mut(workspace_key).ok_or_else(|| {
            ServerError::Internal("AgentHarborFS workspace graph missing".to_string())
        })
    }

    fn resolve_local_id_locked(
        state: &SnapshotServiceState,
        id_or_content_id: &str,
    ) -> ServerResult<String> {
        if state.records.contains_key(id_or_content_id) {
            return Ok(id_or_content_id.to_string());
        }

        if let Some(local_ids) = state.content_index.get(id_or_content_id) {
            if let Some(local_id) =
                local_ids.iter().rev().find(|local_id| state.records.contains_key(*local_id))
            {
                return Ok(local_id.clone());
            }
        }

        Err(ServerError::NotFound(format!(
            "snapshot '{}' not found",
            id_or_content_id
        )))
    }

    fn refresh_record_locked(
        storage_root: &Path,
        state: &mut SnapshotServiceState,
        local_id: &str,
    ) -> ServerResult<SnapshotRecord> {
        let current = state
            .records
            .get(local_id)
            .ok_or_else(|| ServerError::NotFound(format!("snapshot '{}' not found", local_id)))?
            .clone();
        let persisted = rehash_persisted_snapshot_content(
            &storage_root.join("contents").join(&current.local_id),
            &current.local_id,
        )?;

        let old_content_id = current.content_id.clone();
        let refreshed = SnapshotRecord {
            local_id: current.local_id,
            content_id: persisted.content_id,
            algorithm: persisted.algorithm,
            root_hash: persisted.root_hash,
            size_bytes: persisted.size_bytes,
            workspace_key: current.workspace_key,
            workspace_path: current.workspace_path,
            session_id: current.session_id,
            branch_id: current.branch_id,
            name: current.name,
            org_id: current.org_id,
            created_at_unix_ms: current.created_at_unix_ms,
        };

        if refreshed.content_id != old_content_id {
            if let Some(local_ids) = state.content_index.get_mut(&old_content_id) {
                local_ids.retain(|stored| stored != local_id);
                if local_ids.is_empty() {
                    state.content_index.remove(&old_content_id);
                }
            }
            state
                .content_index
                .entry(refreshed.content_id.clone())
                .or_default()
                .push(refreshed.local_id.clone());
        }

        state.records.insert(local_id.to_string(), refreshed.clone());
        Ok(refreshed)
    }

    fn record_from_core(
        workspace_key: PathBuf,
        request: &CreateAgentHarborFsSnapshot,
        metadata: CoreSnapshotMetadata,
        persisted: PersistedSnapshotHash,
    ) -> SnapshotRecord {
        SnapshotRecord {
            local_id: metadata.id.to_string(),
            content_id: persisted.content_id,
            algorithm: persisted.algorithm,
            root_hash: persisted.root_hash,
            size_bytes: persisted.size_bytes,
            workspace_path: workspace_key.to_string_lossy().to_string(),
            workspace_key,
            session_id: request.session_id.clone(),
            branch_id: request.branch_id.clone(),
            name: metadata.name,
            org_id: request.org_id.clone(),
            created_at_unix_ms: metadata.created_at_unix_ms,
        }
    }

    fn tenant_visible(record_tenant: Option<&str>, org_id: &str, allow_unscoped: bool) -> bool {
        match record_tenant {
            Some(owner) => owner == org_id,
            None => allow_unscoped,
        }
    }

    fn to_contract(record: &SnapshotRecord) -> SnapshotMetadata {
        let created_at = Utc
            .timestamp_millis_opt(record.created_at_unix_ms as i64)
            .single()
            .unwrap_or_else(Utc::now);

        SnapshotMetadata {
            id: record.local_id.clone(),
            content_id: record.content_id.clone(),
            algorithm: record.algorithm.clone(),
            root_hash: record.root_hash.clone(),
            size_bytes: record.size_bytes,
            workspace_path: record.workspace_path.clone(),
            session_id: record.session_id.clone(),
            branch_id: record.branch_id.clone(),
            name: record.name.clone(),
            created_at,
        }
    }

    fn to_reference(record: &SnapshotRecord) -> SnapshotReference {
        SnapshotReference {
            kind: "snapshot".to_string(),
            id: record.local_id.clone(),
            content_id: record.content_id.clone(),
        }
    }

    fn to_branch_reference(record: &BranchRecord) -> AgentHarborFsBranchReference {
        AgentHarborFsBranchReference {
            kind: "branch".to_string(),
            id: record.local_id.clone(),
        }
    }

    fn to_branch_contract(
        state: &SnapshotServiceState,
        record: &BranchRecord,
    ) -> ServerResult<AgentHarborFsBranchInfo> {
        let base = state.records.get(&record.base_snapshot_id).ok_or_else(|| {
            ServerError::NotFound(format!(
                "branch '{}' base snapshot '{}' not found",
                record.local_id, record.base_snapshot_id
            ))
        })?;
        let head = state.records.get(&record.head_snapshot_id).ok_or_else(|| {
            ServerError::NotFound(format!(
                "branch '{}' head snapshot '{}' not found",
                record.local_id, record.head_snapshot_id
            ))
        })?;

        let created_at = Utc
            .timestamp_millis_opt(record.created_at_unix_ms as i64)
            .single()
            .unwrap_or_else(Utc::now);
        let updated_at = Utc
            .timestamp_millis_opt(record.updated_at_unix_ms as i64)
            .single()
            .unwrap_or_else(Utc::now);

        Ok(AgentHarborFsBranchInfo {
            id: record.local_id.clone(),
            name: record.name.clone(),
            workspace_path: record.workspace_path.clone(),
            session_id: record.session_id.clone(),
            base_snapshot: Self::to_reference(base),
            head_snapshot: Self::to_reference(head),
            created_at,
            updated_at,
        })
    }

    fn now_unix_ms() -> u64 {
        Utc::now().timestamp_millis().max(0) as u64
    }

    fn next_branch_id(state: &SnapshotServiceState) -> ServerResult<String> {
        for _ in 0..32 {
            let id = BranchId::new().to_string();
            if !state.branches.contains_key(&id) {
                return Ok(id);
            }
        }

        Err(ServerError::Internal(
            "failed to allocate unique AgentHarborFS branch id".to_string(),
        ))
    }

    fn canonical_workspace_path(workspace_path: &str) -> ServerResult<PathBuf> {
        let path = PathBuf::from(workspace_path);
        if !path.is_absolute() {
            return Err(ServerError::BadRequest(format!(
                "workspace path '{}' must be absolute",
                workspace_path
            )));
        }
        if !path.is_dir() {
            return Err(ServerError::BadRequest(format!(
                "workspace path '{}' must be an existing directory",
                workspace_path
            )));
        }
        dunce::canonicalize(&path).map_err(|err| {
            ServerError::BadRequest(format!(
                "workspace path '{}' could not be canonicalized: {}",
                workspace_path, err
            ))
        })
    }

    fn record_path(&self, local_id: &str) -> PathBuf {
        self.storage_root.join("records").join(format!("{local_id}.json"))
    }

    fn branch_path(&self, local_id: &str) -> PathBuf {
        self.storage_root.join("branches").join(format!("{local_id}.json"))
    }

    fn import_mount_path(&self, import_id: &str) -> PathBuf {
        // macOS mounts the import under a short `/tmp` path rather than under
        // `storage_root`, which can sit deep enough to exceed the limits a
        // mount path has to respect.
        //
        // The directory is per-user because `/tmp` is not. A machine that runs
        // CI and interactive work -- which this one does -- has the runner user
        // create the shared directory `drwxr-xr-x` first, and every other
        // user's run then fails at `create_dir_all` with
        // `Permission denied (os error 13)`; it is what three `ah-rest-server`
        // snapshot tests were failing on. The uid keeps the path short, so the
        // reason this arm exists still holds.
        #[cfg(target_os = "macos")]
        {
            // SAFETY: `getuid` is always safe; it reads the caller's own uid.
            let uid = unsafe { libc::getuid() };
            PathBuf::from("/tmp")
                .join(format!("agent-harbor-agentharborfs-imports-{uid}"))
                .join(import_id)
                .join("mount")
        }

        #[cfg(not(target_os = "macos"))]
        {
            self.storage_root.join("imports").join(import_id).join("mount")
        }
    }

    fn content_path(&self, local_id: &str) -> PathBuf {
        self.storage_root.join("contents").join(local_id)
    }

    fn persist_record(&self, record: &SnapshotRecord) -> ServerResult<()> {
        fs::create_dir_all(self.storage_root.join("records")).map_err(|err| {
            ServerError::Internal(format!("failed to create snapshot record directory: {err}"))
        })?;
        let bytes = serde_json::to_vec_pretty(record).map_err(|err| {
            ServerError::Internal(format!("failed to encode snapshot record: {err}"))
        })?;
        fs::write(self.record_path(&record.local_id), bytes).map_err(|err| {
            ServerError::Internal(format!("failed to persist snapshot record: {err}"))
        })
    }

    fn persist_branch_record(&self, record: &BranchRecord) -> ServerResult<()> {
        fs::create_dir_all(self.storage_root.join("branches")).map_err(|err| {
            ServerError::Internal(format!("failed to create branch record directory: {err}"))
        })?;
        let bytes = serde_json::to_vec_pretty(record).map_err(|err| {
            ServerError::Internal(format!("failed to encode branch record: {err}"))
        })?;
        fs::write(self.branch_path(&record.local_id), bytes)
            .map_err(|err| ServerError::Internal(format!("failed to persist branch record: {err}")))
    }

    fn advance_branch_head_locked(
        &self,
        state: &mut SnapshotServiceState,
        snapshot: &SnapshotRecord,
    ) -> ServerResult<()> {
        let Some(branch_id) = snapshot.branch_id.as_deref() else {
            return Ok(());
        };
        let Some(branch) = state.branches.get_mut(branch_id) else {
            return Ok(());
        };

        if branch.workspace_key != snapshot.workspace_key {
            return Err(ServerError::BadRequest(format!(
                "snapshot workspace '{}' does not match branch '{}' workspace '{}'",
                snapshot.workspace_path, branch.local_id, branch.workspace_path
            )));
        }

        branch.head_snapshot_id = snapshot.local_id.clone();
        branch.updated_at_unix_ms = snapshot.created_at_unix_ms;
        let persisted = branch.clone();
        self.persist_branch_record(&persisted)
    }

    fn persist_snapshot_content(
        &self,
        graph: &WorkspaceGraph,
        snapshot_id: SnapshotId,
    ) -> ServerResult<PathBuf> {
        let contents_dir = self.storage_root.join("contents");
        let tmp_dir = self.storage_root.join("tmp");
        fs::create_dir_all(&contents_dir).map_err(|err| {
            ServerError::Internal(format!(
                "failed to create snapshot content directory: {err}"
            ))
        })?;
        fs::create_dir_all(&tmp_dir).map_err(|err| {
            ServerError::Internal(format!("failed to create snapshot temp directory: {err}"))
        })?;

        let local_id = snapshot_id.to_string();
        let target = self.content_path(&local_id);
        let staging = tmp_dir.join(format!("{local_id}-{}", Uuid::new_v4()));
        graph
            .core
            .export_snapshot_materialized(snapshot_id, &staging, None)
            .map_err(map_fs_error)?;

        remove_dir_all_if_exists(&target)?;
        fs::rename(&staging, &target).map_err(|err| {
            ServerError::Internal(format!(
                "failed to install persisted snapshot content '{}': {err}",
                target.display()
            ))
        })?;
        Ok(target)
    }

    fn manifest_for_snapshot_id(
        &self,
        source_kind: &str,
        source_id: &str,
        snapshot_id: &str,
        query: &AgentHarborFsManifestQuery,
    ) -> ServerResult<AgentHarborFsManifestResponse> {
        let snapshot_id = {
            let state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            Self::resolve_local_id_locked(&state, snapshot_id)?
        };
        let root = self.content_path(&snapshot_id);
        ensure_snapshot_content_exists(&root, &snapshot_id)?;

        let full_entries = collect_manifest_entries(&self.cas, &root)?;
        let manifest_hash = canonical_manifest_hash(&snapshot_id, &full_entries)?;
        let prefix = normalize_manifest_prefix(query.prefix.as_deref())?;
        let filtered = full_entries
            .into_iter()
            .filter(|entry| prefix.as_ref().is_none_or(|prefix| entry.path.starts_with(prefix)))
            .collect::<Vec<_>>();
        let total_entries = filtered.len();
        let cursor = parse_manifest_cursor(query.cursor.as_deref())?;
        if cursor > total_entries {
            return Err(ServerError::BadRequest(format!(
                "manifest cursor '{}' is past the end of the result set",
                query.cursor.as_deref().unwrap_or_default()
            )));
        }
        let limit = query.limit.unwrap_or(total_entries.saturating_sub(cursor));
        if limit == 0 && query.limit.is_some() {
            return Err(ServerError::BadRequest(
                "manifest limit must be greater than zero".to_string(),
            ));
        }
        let end = cursor.saturating_add(limit).min(total_entries);
        let entries = filtered[cursor..end].to_vec();
        let next_cursor = (end < total_entries).then(|| end.to_string());

        Ok(AgentHarborFsManifestResponse {
            version: 1,
            source_kind: source_kind.to_string(),
            source_id: source_id.to_string(),
            snapshot_id,
            algorithm: "b3".to_string(),
            manifest_hash,
            entries,
            total_entries,
            next_cursor,
        })
    }

    /// Export `manifest` and its blobs as an AHR file. The blobs of an
    /// imported branch (`import`) are read through the import, so the export
    /// carries only blobs the import holds, never bytes the shared store holds
    /// for another tenant under a hash the import's manifest names.
    fn export_ahr_for_manifest(
        &self,
        manifest: AgentHarborFsManifestResponse,
        include_snapshot: AgentHarborFsAhrIncludeSnapshot,
        import: Option<&ImportedBranchRuntime>,
    ) -> ServerResult<AgentHarborFsAhrExport> {
        if include_snapshot == AgentHarborFsAhrIncludeSnapshot::Slim {
            return Err(ServerError::NotImplemented(
                "AgentHarborFS AHR export includeSnapshot=slim".to_string(),
            ));
        }
        if manifest.algorithm != "b3" {
            return Err(ServerError::BadRequest(format!(
                "unsupported AgentHarborFS manifest algorithm '{}'",
                manifest.algorithm
            )));
        }

        let mut unique_blobs = BTreeMap::<String, u64>::new();
        for entry in manifest
            .entries
            .iter()
            .filter(|entry| entry.kind != AgentHarborFsManifestEntryKind::Directory)
        {
            unique_blobs.entry(entry.hash.clone()).or_insert(entry.size);
        }

        let tmp_dir = self.storage_root.join("tmp");
        fs::create_dir_all(&tmp_dir).map_err(|err| {
            ServerError::Internal(format!(
                "failed to create AgentHarborFS AHR temp directory: {err}"
            ))
        })?;
        let temp = tempfile::NamedTempFile::new_in(&tmp_dir).map_err(|err| {
            ServerError::Internal(format!(
                "failed to create AgentHarborFS AHR export file: {err}"
            ))
        })?;
        let mut writer = SnapshotPayloadWriter::create(temp.path()).map_err(|err| {
            ServerError::Internal(format!("failed to start AgentHarborFS AHR export: {err}"))
        })?;
        writer.append_manifest(&manifest).map_err(|err| {
            ServerError::Internal(format!(
                "failed to append AgentHarborFS manifest to AHR: {err}"
            ))
        })?;

        let mut carried_blobs = 0usize;
        let mut carried_bytes = 0u64;
        for (hash, expected_size) in &unique_blobs {
            let bytes = match import {
                Some(import) => import.blob_for_hash(hash)?,
                None => self.cas.read_blob(hash).map_err(|err| map_cas_read_error(err, hash))?,
            };
            if bytes.len() as u64 != *expected_size {
                return Err(ServerError::Internal(format!(
                    "AgentHarborFS CAS blob '{}' has {} bytes, manifest expected {}",
                    hash,
                    bytes.len(),
                    expected_size
                )));
            }
            writer
                .append_blob(SnapshotBlobPayload {
                    algorithm: manifest.algorithm.clone(),
                    hash: hash.clone(),
                    bytes,
                })
                .map_err(|err| {
                    ServerError::Internal(format!(
                        "failed to append AgentHarborFS blob to AHR: {err}"
                    ))
                })?;
            carried_blobs = carried_blobs.saturating_add(1);
            carried_bytes = carried_bytes.saturating_add(*expected_size);
        }
        writer.finish().map_err(|err| {
            ServerError::Internal(format!(
                "failed to finalize AgentHarborFS AHR export: {err}"
            ))
        })?;
        let bytes = fs::read(temp.path()).map_err(|err| {
            ServerError::Internal(format!(
                "failed to read AgentHarborFS AHR export file: {err}"
            ))
        })?;

        Ok(AgentHarborFsAhrExport {
            bytes,
            source_kind: manifest.source_kind,
            source_id: manifest.source_id,
            snapshot_id: manifest.snapshot_id,
            manifest_hash: manifest.manifest_hash,
            include_snapshot,
            carried_blobs,
            carried_bytes,
        })
    }

    /// The directory holding snapshot `id`'s persisted content, for a caller
    /// that copies it itself: a hosted executor materializes a seek view or a
    /// fork through a capability handle that never follows a link at the
    /// target (`ah_cli::server::executor_workspace`), which
    /// [`AgentHarborFsSnapshotManager::materialize_snapshot`]'s `std::fs`
    /// copy does not guarantee. The directory is this service's own store;
    /// it must only be read.
    pub fn snapshot_content_dir(&self, id: &str) -> ServerResult<PathBuf> {
        let record = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            let local_id = Self::resolve_local_id_locked(&state, id)?;
            let record = Self::refresh_record_locked(&self.storage_root, &mut state, &local_id)?;
            self.persist_record(&record)?;
            record
        };
        let source = self.content_path(&record.local_id);
        ensure_snapshot_content_exists(&source, &record.local_id)?;
        Ok(source)
    }

    fn storage_root_for_config(config: &ServerConfig) -> ServerResult<PathBuf> {
        if let Some(recordings_dir) = &config.recordings_dir {
            return Ok(recordings_dir.join("agentharborfs-snapshots"));
        }

        let Some(database_path) = sqlite_database_path(&config.database_path) else {
            return Ok(std::env::temp_dir()
                .join("agent-harbor-rest-snapshots")
                .join(format!("ephemeral-{}", Uuid::new_v4())));
        };

        if database_path == Path::new(":memory:") {
            return Ok(std::env::temp_dir()
                .join("agent-harbor-rest-snapshots")
                .join(format!("ephemeral-{}", Uuid::new_v4())));
        }

        let database_path = if database_path.is_absolute() {
            database_path
        } else {
            std::env::current_dir()
                .map_err(|err| {
                    ServerError::Internal(format!("failed to resolve current directory: {err}"))
                })?
                .join(database_path)
        };
        let file_name = database_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("agent-harbor.sqlite");
        let parent = database_path.parent().unwrap_or_else(|| Path::new("."));
        Ok(parent.join(format!("{file_name}.agentharborfs-snapshots")))
    }

    fn import_runtime_for_branch(
        &self,
        branch_id: &str,
    ) -> ServerResult<Option<Arc<ImportedBranchRuntime>>> {
        let state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let Some(import_id) = state.imports_by_branch.get(branch_id) else {
            return Ok(None);
        };
        Ok(state.imports.get(import_id).map(|imported| imported.runtime.clone()))
    }

    fn ensure_import_branch_id_available_locked(
        state: &SnapshotServiceState,
        branch_id: &str,
    ) -> ServerResult<()> {
        if state.branches.contains_key(branch_id) || state.imports_by_branch.contains_key(branch_id)
        {
            return Err(ServerError::BadRequest(format!(
                "AgentHarborFS import branch '{}' already exists",
                branch_id
            )));
        }
        Ok(())
    }

    fn local_import_branch_id(
        source_branch_id: &str,
        org_id: Option<&str>,
        import_id: &str,
    ) -> String {
        if org_id.is_some() {
            format!("{source_branch_id}-import-{import_id}")
        } else {
            source_branch_id.to_string()
        }
    }

    fn mutate_local_branch_head(
        &self,
        branch_id: &str,
        expected_head: Option<&str>,
        mutation: BranchMutation,
    ) -> ServerResult<BranchFsMutationResponse> {
        let tmp_dir = self.storage_root.join("tmp");
        fs::create_dir_all(&tmp_dir).map_err(|err| {
            ServerError::Internal(format!("failed to create snapshot temp directory: {err}"))
        })?;

        let staging_dir = tempfile::Builder::new()
            .prefix("branchfs-mutation-")
            .tempdir_in(&tmp_dir)
            .map_err(|err| {
                ServerError::Internal(format!("failed to stage BranchFS mutation: {err}"))
            })?;
        let staging_root = staging_dir.path().join("root");

        let mut state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        if state.imports_by_branch.contains_key(branch_id) {
            return Err(ServerError::Forbidden(format!(
                "BranchFS mutations are disabled for read-only imported branch '{branch_id}'"
            )));
        }
        let branch = state
            .branches
            .get(branch_id)
            .ok_or_else(|| ServerError::NotFound(format!("branch '{}' not found", branch_id)))?
            .clone();
        let head = state.records.get(&branch.head_snapshot_id).ok_or_else(|| {
            ServerError::NotFound(format!(
                "branch '{}' head snapshot '{}' not found",
                branch.local_id, branch.head_snapshot_id
            ))
        })?;

        if let Some(expected) = expected_head {
            let normalized = normalize_expected_head(expected)?;
            if normalized != head.local_id && normalized != head.content_id {
                return Err(ServerError::PreconditionFailedWithDetails {
                    detail: format!(
                        "branch '{}' head changed; currentHead={} currentHeadContentId={} expectedHead={}",
                        branch.local_id, head.local_id, head.content_id, normalized
                    ),
                    current_head: head.local_id.clone(),
                    current_head_content: head.content_id.clone(),
                    expected_head: normalized,
                });
            }
        }

        let source_root = self.content_path(&head.local_id);
        ensure_snapshot_content_exists(&source_root, &head.local_id)?;
        copy_dir_all(&source_root, &staging_root)?;
        apply_branch_mutation(&staging_root, &mutation)?;

        let snapshot_id = SnapshotId::new().to_string();
        let target = self.content_path(&snapshot_id);
        remove_dir_all_if_exists(&target)?;
        fs::rename(&staging_root, &target).map_err(|err| {
            ServerError::Internal(format!(
                "failed to install BranchFS snapshot content '{}': {err}",
                target.display()
            ))
        })?;
        index_snapshot_content_to_cas(&self.cas, &target)?;
        let persisted = rehash_persisted_snapshot_content(&target, &snapshot_id)?;
        let now = Self::now_unix_ms();
        let record = SnapshotRecord {
            local_id: snapshot_id.clone(),
            content_id: persisted.content_id,
            algorithm: persisted.algorithm,
            root_hash: persisted.root_hash,
            size_bytes: persisted.size_bytes,
            workspace_key: branch.workspace_key.clone(),
            workspace_path: branch.workspace_path.clone(),
            session_id: branch.session_id.clone(),
            branch_id: Some(branch.local_id.clone()),
            name: Some(format!("{} BranchFS mutation", mutation.operation())),
            org_id: branch.org_id.clone(),
            created_at_unix_ms: now,
        };
        self.persist_record(&record)?;

        state
            .content_index
            .entry(record.content_id.clone())
            .or_default()
            .push(record.local_id.clone());
        state.records.insert(record.local_id.clone(), record.clone());

        let branch_record = state
            .branches
            .get_mut(branch_id)
            .ok_or_else(|| ServerError::NotFound(format!("branch '{}' not found", branch_id)))?;
        let previous_head_snapshot_id = branch_record.head_snapshot_id.clone();
        branch_record.head_snapshot_id = record.local_id.clone();
        branch_record.updated_at_unix_ms = now;
        let persisted_branch = branch_record.clone();
        self.persist_branch_record(&persisted_branch)?;

        Ok(BranchFsMutationResponse {
            branch_id: branch.local_id,
            operation: mutation.operation().to_string(),
            path: mutation.path(),
            destination_path: mutation.destination_path(),
            head: BranchFsHeadMetadata {
                previous_head_snapshot_id,
                head_snapshot_id: record.local_id,
                head_content_id: record.content_id,
            },
        })
    }

    fn valid_share_record(&self, token: &str) -> ServerResult<ShareTokenRecord> {
        let token_hash = share_token_hash(token);
        let now_ms = Self::now_unix_ms();
        let state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let record = state.share_tokens_by_hash.get(&token_hash).ok_or_else(|| {
            ServerError::Forbidden("AgentHarborFS share token is invalid".to_string())
        })?;
        if record.revoked {
            return Err(ServerError::Forbidden(
                "AgentHarborFS share token has been revoked".to_string(),
            ));
        }
        if now_ms >= record.expires_at_unix_ms {
            return Err(ServerError::Forbidden(
                "AgentHarborFS share token has expired".to_string(),
            ));
        }
        Ok(record.clone())
    }

    fn remove_share_tokens_for_resource(
        state: &mut SnapshotServiceState,
        scope: ShareScope,
        identifier: &str,
    ) {
        let token_hashes = state
            .share_tokens_by_hash
            .iter()
            .filter(|&(_hash, record)| record.scope == scope && record.identifier == identifier)
            .map(|(hash, _record)| hash.clone())
            .collect::<Vec<_>>();

        for token_hash in token_hashes {
            state.share_tokens_by_hash.remove(&token_hash);
            let token_id = share_token_id_from_hash(&token_hash);
            state.share_token_hashes_by_id.remove(&token_id);
            tracing::info!(
                audit_event = "agentharborfs.share_token_revoked",
                token_id = %token_id,
                identifier = %identifier,
                scope = %scope.as_str(),
                "revoked AgentHarborFS share capability token for deleted resource"
            );
        }
    }
}

impl SnapshotServiceState {
    fn load(storage_root: &Path) -> ServerResult<Self> {
        fs::create_dir_all(storage_root.join("records")).map_err(|err| {
            ServerError::Internal(format!("failed to create snapshot record directory: {err}"))
        })?;
        fs::create_dir_all(storage_root.join("contents")).map_err(|err| {
            ServerError::Internal(format!(
                "failed to create snapshot content directory: {err}"
            ))
        })?;
        fs::create_dir_all(storage_root.join("branches")).map_err(|err| {
            ServerError::Internal(format!("failed to create branch record directory: {err}"))
        })?;
        fs::create_dir_all(storage_root.join("imports")).map_err(|err| {
            ServerError::Internal(format!("failed to create import directory: {err}"))
        })?;

        let mut state = Self::default();
        for entry in fs::read_dir(storage_root.join("records")).map_err(|err| {
            ServerError::Internal(format!("failed to read snapshot record directory: {err}"))
        })? {
            let entry = entry.map_err(|err| {
                ServerError::Internal(format!("failed to read snapshot record entry: {err}"))
            })?;
            if entry.path().extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }

            let record = load_snapshot_record(&entry.path())?;
            if !storage_root.join("contents").join(&record.local_id).is_dir() {
                tracing::warn!(
                    snapshot_id = %record.local_id,
                    "skipping persisted snapshot record without content directory"
                );
                continue;
            }

            state
                .content_index
                .entry(record.content_id.clone())
                .or_default()
                .push(record.local_id.clone());
            state.records.insert(record.local_id.clone(), record);
        }

        for entry in fs::read_dir(storage_root.join("branches")).map_err(|err| {
            ServerError::Internal(format!("failed to read branch record directory: {err}"))
        })? {
            let entry = entry.map_err(|err| {
                ServerError::Internal(format!("failed to read branch record entry: {err}"))
            })?;
            if entry.path().extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }

            let record = load_branch_record(&entry.path())?;
            if !state.records.contains_key(&record.base_snapshot_id)
                || !state.records.contains_key(&record.head_snapshot_id)
            {
                tracing::warn!(
                    branch_id = %record.local_id,
                    "skipping persisted branch record with missing base/head snapshot"
                );
                continue;
            }
            state.branches.insert(record.local_id.clone(), record);
        }

        Ok(state)
    }
}

impl Default for AgentHarborFsSnapshotService {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceGraph {
    /// The workspace's AgentHarborFS core, over a persistent store under
    /// `storage_root/stores/` (one per workspace): its snapshots and branches
    /// survive the server (`AgentHarborFS-Persistence.md`).
    fn new(storage_root: &Path, workspace_path: &Path) -> ServerResult<Self> {
        let key = blake3::hash(workspace_path.to_string_lossy().as_bytes());
        let store = storage_root.join("stores").join(&key.to_hex()[..32]);
        let config = FsConfig {
            backstore: BackstoreMode::Persistent { root: store },
            overlay: OverlayConfig {
                enabled: true,
                lower_root: Some(workspace_path.to_path_buf()),
                materialization: MaterializationMode::Eager,
                ..OverlayConfig::default()
            },
            ..FsConfig::default()
        };

        Ok(Self {
            core: FsCore::new(config).map_err(map_fs_error)?,
        })
    }

    fn create_materialized_snapshot(&mut self, name: Option<&str>) -> ServerResult<SnapshotId> {
        let branch = self
            .core
            .branch_create_from_current(Some("rest-snapshot-capture"))
            .map_err(map_fs_error)?;
        let snapshot_result = self.core.snapshot_create_for_branch(branch, name);
        let delete_result = self.core.branch_delete(branch, true);

        match (snapshot_result, delete_result) {
            (Ok(snapshot_id), Ok(_)) => Ok(snapshot_id),
            (Ok(snapshot_id), Err(err)) => {
                tracing::warn!(?err, %snapshot_id, "failed to delete temporary snapshot branch");
                Ok(snapshot_id)
            }
            (Err(snapshot_err), Ok(_)) => Err(map_fs_error(snapshot_err)),
            (Err(snapshot_err), Err(delete_err)) => Err(ServerError::Internal(format!(
                "failed to create snapshot ({}) and cleanup branch ({})",
                snapshot_err, delete_err
            ))),
        }
    }
}

impl AgentHarborFsSnapshotManager for AgentHarborFsSnapshotService {
    fn create_snapshot(
        &self,
        request: CreateAgentHarborFsSnapshot,
    ) -> ServerResult<SnapshotMetadata> {
        let workspace_key = Self::canonical_workspace_path(&request.workspace_path)?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let graph = self.ensure_workspace_graph(&mut state, &workspace_key)?;
        let snapshot_id = graph.create_materialized_snapshot(request.name.as_deref())?;
        let metadata = graph.core.snapshot_metadata(snapshot_id).map_err(map_fs_error)?;
        let content_path = self.persist_snapshot_content(graph, snapshot_id)?;
        index_snapshot_content_to_cas(&self.cas, &content_path)?;
        let persisted = rehash_persisted_snapshot_content(&content_path, &snapshot_id.to_string())?;
        let record = Self::record_from_core(workspace_key, &request, metadata, persisted);
        let contract = Self::to_contract(&record);
        self.persist_record(&record)?;

        state
            .content_index
            .entry(record.content_id.clone())
            .or_default()
            .push(record.local_id.clone());
        state.records.insert(record.local_id.clone(), record);
        let stored = state
            .records
            .get(&contract.id)
            .ok_or_else(|| {
                ServerError::Internal("snapshot record missing after insert".to_string())
            })?
            .clone();
        self.advance_branch_head_locked(&mut state, &stored)?;

        Ok(contract)
    }

    fn list_snapshots(&self, query: &ListSnapshotsQuery) -> ServerResult<ListSnapshotsResponse> {
        let workspace_filter = query
            .workspace_path
            .as_deref()
            .map(Self::canonical_workspace_path)
            .transpose()?;

        let state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let mut snapshots = state
            .records
            .values()
            .filter(|record| {
                workspace_filter
                    .as_ref()
                    .is_none_or(|workspace| &record.workspace_key == workspace)
            })
            .filter(|record| {
                query
                    .session_id
                    .as_ref()
                    .is_none_or(|session_id| record.session_id.as_ref() == Some(session_id))
            })
            .filter(|record| {
                query
                    .branch_id
                    .as_ref()
                    .is_none_or(|branch_id| record.branch_id.as_ref() == Some(branch_id))
            })
            .map(Self::to_contract)
            .collect::<Vec<_>>();
        snapshots.sort_by_key(|snapshot| snapshot.created_at);

        Ok(ListSnapshotsResponse { snapshots })
    }

    fn list_snapshots_for_tenant(
        &self,
        query: &ListSnapshotsQuery,
        org_id: &str,
        allow_unscoped: bool,
    ) -> ServerResult<ListSnapshotsResponse> {
        let workspace_filter = query
            .workspace_path
            .as_deref()
            .map(Self::canonical_workspace_path)
            .transpose()?;

        let state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let mut snapshots = state
            .records
            .values()
            .filter(|record| Self::tenant_visible(record.org_id.as_deref(), org_id, allow_unscoped))
            .filter(|record| {
                workspace_filter
                    .as_ref()
                    .is_none_or(|workspace| &record.workspace_key == workspace)
            })
            .filter(|record| {
                query
                    .session_id
                    .as_ref()
                    .is_none_or(|session_id| record.session_id.as_ref() == Some(session_id))
            })
            .filter(|record| {
                query
                    .branch_id
                    .as_ref()
                    .is_none_or(|branch_id| record.branch_id.as_ref() == Some(branch_id))
            })
            .map(Self::to_contract)
            .collect::<Vec<_>>();
        snapshots.sort_by_key(|snapshot| snapshot.created_at);

        Ok(ListSnapshotsResponse { snapshots })
    }

    fn get_snapshot(&self, id: &str) -> ServerResult<SnapshotMetadata> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let local_id = Self::resolve_local_id_locked(&state, id)?;
        let record = Self::refresh_record_locked(&self.storage_root, &mut state, &local_id)?;
        self.persist_record(&record)?;
        Ok(Self::to_contract(&record))
    }

    fn snapshot_tenant_id(&self, id: &str) -> ServerResult<Option<String>> {
        let state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let local_id = Self::resolve_local_id_locked(&state, id)?;
        let record = state
            .records
            .get(&local_id)
            .ok_or_else(|| ServerError::NotFound(format!("snapshot '{}' not found", id)))?;
        Ok(record.org_id.clone())
    }

    fn delete_snapshot(&self, id: &str) -> ServerResult<DeleteSnapshotResponse> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let local_id = Self::resolve_local_id_locked(&state, id)?;
        let record = state
            .records
            .get(&local_id)
            .ok_or_else(|| ServerError::NotFound(format!("snapshot '{}' not found", id)))?
            .clone();
        let snapshot_id = SnapshotId::from_str(&record.local_id)
            .map_err(|err| ServerError::Internal(format!("invalid stored snapshot id: {}", err)))?;

        // The workspace's store outlives the server, so its snapshot is
        // deleted there even when nothing opened the store yet this run.
        if Path::new(&record.workspace_key).is_dir() {
            let graph = self.ensure_workspace_graph(&mut state, &record.workspace_key)?;
            match graph.core.snapshot_delete(snapshot_id) {
                Ok(()) | Err(agentharborfs_core::FsError::NotFound) => {}
                Err(err) => return Err(map_fs_error(err)),
            }
        }

        remove_file_if_exists(self.record_path(&record.local_id))?;
        remove_dir_all_if_exists(self.content_path(&record.local_id))?;
        state.records.remove(&local_id);
        Self::remove_share_tokens_for_resource(&mut state, ShareScope::Snapshot, &record.local_id);

        if let Some(local_ids) = state.content_index.get_mut(&record.content_id) {
            local_ids.retain(|stored| stored != &record.local_id);
            if local_ids.is_empty() {
                state.content_index.remove(&record.content_id);
            }
        }

        Ok(DeleteSnapshotResponse {
            id: record.local_id,
            content_id: record.content_id,
            deleted: true,
        })
    }

    fn diff_snapshots(&self, id: &str, against: &str) -> ServerResult<SnapshotDiffResponse> {
        let temp_dir = tempfile::tempdir().map_err(|err| {
            ServerError::Internal(format!("failed to create snapshot diff directory: {}", err))
        })?;
        let (from_record, to_record, persisted_from_dir, persisted_to_dir) = {
            let state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            let to_id = Self::resolve_local_id_locked(&state, id)?;
            let from_id = Self::resolve_local_id_locked(&state, against)?;
            let from_record = state
                .records
                .get(&from_id)
                .ok_or_else(|| ServerError::NotFound(format!("snapshot '{}' not found", against)))?
                .clone();
            let to_record = state
                .records
                .get(&to_id)
                .ok_or_else(|| ServerError::NotFound(format!("snapshot '{}' not found", id)))?
                .clone();
            let from_dir = self.content_path(&from_record.local_id);
            let to_dir = self.content_path(&to_record.local_id);
            (from_record, to_record, from_dir, to_dir)
        };
        ensure_snapshot_content_exists(&persisted_from_dir, &from_record.local_id)?;
        ensure_snapshot_content_exists(&persisted_to_dir, &to_record.local_id)?;
        let from_dir = temp_dir.path().join("from");
        let to_dir = temp_dir.path().join("to");
        copy_dir_all(&persisted_from_dir, &from_dir)?;
        copy_dir_all(&persisted_to_dir, &to_dir)?;

        let diff = git_diff(&from_dir, &to_dir, false)?;
        let stat = git_diff(&from_dir, &to_dir, true)?;
        let files = git_file_stats(&from_dir, &to_dir)?;
        let files_changed = files.len();
        let lines_added = files.iter().map(|file| file.lines_added).sum();
        let lines_removed = files.iter().map(|file| file.lines_removed).sum();

        Ok(SnapshotDiffResponse {
            from: Self::to_reference(&from_record),
            to: Self::to_reference(&to_record),
            diff: normalize_no_index_diff(&diff),
            stat: normalize_no_index_diff(&stat),
            files_changed,
            lines_added,
            lines_removed,
            files,
        })
    }

    fn read_snapshot_file(&self, id: &str, path: &str) -> ServerResult<AgentHarborFsFileContent> {
        let relative_path = safe_agentharborfs_snapshot_relative_path(path)?;
        let (local_id, root) = {
            let state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            let local_id = Self::resolve_local_id_locked(&state, id)?;
            let record = state
                .records
                .get(&local_id)
                .ok_or_else(|| ServerError::NotFound(format!("snapshot '{}' not found", id)))?;
            (record.local_id.clone(), self.content_path(&record.local_id))
        };
        ensure_snapshot_content_exists(&root, &local_id)?;
        let file_path = root.join(&relative_path);
        let metadata = safe_snapshot_file_metadata(&root, &relative_path).map_err(|err| {
            if matches!(&err, ServerError::NotFound(_)) {
                ServerError::NotFound(format!(
                    "snapshot '{}' file '{}' not found",
                    local_id,
                    relative_path.display()
                ))
            } else {
                err
            }
        })?;
        let bytes = fs::read(&file_path).map_err(|err| {
            ServerError::Internal(format!(
                "failed to read snapshot file '{}': {err}",
                file_path.display()
            ))
        })?;
        let binary = std::str::from_utf8(&bytes).is_err();
        let content_type = snapshot_file_content_type(&relative_path, &bytes);

        Ok(AgentHarborFsFileContent {
            path: relative_path.to_string_lossy().replace('\\', "/"),
            snapshot_id: local_id,
            size_bytes: metadata.len(),
            bytes,
            content_type,
            binary,
        })
    }

    fn create_branch(
        &self,
        request: CreateAgentHarborFsBranch,
    ) -> ServerResult<AgentHarborFsBranchInfo> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let base_id = Self::resolve_local_id_locked(&state, &request.from_snapshot)?;
        let base_record = Self::refresh_record_locked(&self.storage_root, &mut state, &base_id)?;
        self.persist_record(&base_record)?;
        let (workspace_key, workspace_path) =
            if let Some(workspace_path) = request.workspace_path.as_deref() {
                let workspace_key = Self::canonical_workspace_path(workspace_path)?;
                let workspace_path = workspace_key.to_string_lossy().to_string();
                (workspace_key, workspace_path)
            } else {
                (
                    base_record.workspace_key.clone(),
                    base_record.workspace_path.clone(),
                )
            };
        let branch_id = Self::next_branch_id(&state)?;
        let now = Self::now_unix_ms();
        let record = BranchRecord {
            local_id: branch_id,
            workspace_key,
            workspace_path,
            session_id: request.session_id.or(base_record.session_id.clone()),
            name: request.name,
            org_id: request.org_id.or(base_record.org_id.clone()),
            base_snapshot_id: base_record.local_id.clone(),
            head_snapshot_id: base_record.local_id,
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
        };

        let contract = Self::to_branch_contract(&state, &record)?;
        self.persist_branch_record(&record)?;
        state.branches.insert(record.local_id.clone(), record);
        Ok(contract)
    }

    fn materialize_snapshot(&self, id: &str, target_path: &Path) -> ServerResult<SnapshotMetadata> {
        if !target_path.is_absolute() {
            return Err(ServerError::BadRequest(format!(
                "snapshot materialization path '{}' must be absolute",
                target_path.display()
            )));
        }

        let record = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            let local_id = Self::resolve_local_id_locked(&state, id)?;
            let record = Self::refresh_record_locked(&self.storage_root, &mut state, &local_id)?;
            self.persist_record(&record)?;
            record
        };

        let source = self.content_path(&record.local_id);
        ensure_snapshot_content_exists(&source, &record.local_id)?;
        remove_path_if_exists(target_path)?;
        fs::create_dir_all(target_path).map_err(|err| {
            ServerError::Internal(format!(
                "failed to create snapshot materialization directory '{}': {err}",
                target_path.display()
            ))
        })?;
        copy_dir_all(&source, target_path)?;
        Ok(Self::to_contract(&record))
    }

    fn list_branches(
        &self,
        query: &ListAgentHarborFsBranchesQuery,
    ) -> ServerResult<ListAgentHarborFsBranchesResponse> {
        let workspace_filter = query
            .workspace_path
            .as_deref()
            .map(Self::canonical_workspace_path)
            .transpose()?;

        let state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let mut branches = state
            .branches
            .values()
            .filter(|record| {
                workspace_filter
                    .as_ref()
                    .is_none_or(|workspace| &record.workspace_key == workspace)
            })
            .filter(|record| {
                query
                    .session_id
                    .as_ref()
                    .is_none_or(|session_id| record.session_id.as_ref() == Some(session_id))
            })
            .map(|record| Self::to_branch_contract(&state, record))
            .collect::<ServerResult<Vec<_>>>()?;
        branches.sort_by_key(|branch| branch.created_at);

        Ok(ListAgentHarborFsBranchesResponse { branches })
    }

    fn list_branches_for_tenant(
        &self,
        query: &ListAgentHarborFsBranchesQuery,
        org_id: &str,
        allow_unscoped: bool,
    ) -> ServerResult<ListAgentHarborFsBranchesResponse> {
        let workspace_filter = query
            .workspace_path
            .as_deref()
            .map(Self::canonical_workspace_path)
            .transpose()?;

        let state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let mut branches = state
            .branches
            .values()
            .filter(|record| Self::tenant_visible(record.org_id.as_deref(), org_id, allow_unscoped))
            .filter(|record| {
                workspace_filter
                    .as_ref()
                    .is_none_or(|workspace| &record.workspace_key == workspace)
            })
            .filter(|record| {
                query
                    .session_id
                    .as_ref()
                    .is_none_or(|session_id| record.session_id.as_ref() == Some(session_id))
            })
            .map(|record| Self::to_branch_contract(&state, record))
            .collect::<ServerResult<Vec<_>>>()?;
        branches.sort_by_key(|branch| branch.created_at);

        Ok(ListAgentHarborFsBranchesResponse { branches })
    }

    fn get_branch(&self, id: &str) -> ServerResult<AgentHarborFsBranchInfo> {
        let state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let record = state
            .branches
            .get(id)
            .ok_or_else(|| ServerError::NotFound(format!("branch '{}' not found", id)))?;
        Self::to_branch_contract(&state, record)
    }

    fn branch_tenant_id(&self, id: &str) -> ServerResult<Option<String>> {
        let state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        if let Some(import_id) = state.imports_by_branch.get(id) {
            let imported = state
                .imports
                .get(import_id)
                .ok_or_else(|| ServerError::NotFound(format!("branch '{}' not found", id)))?;
            return Ok(imported.org_id.clone());
        }
        let record = state
            .branches
            .get(id)
            .ok_or_else(|| ServerError::NotFound(format!("branch '{}' not found", id)))?;
        Ok(record.org_id.clone())
    }

    fn delete_branch(&self, id: &str) -> ServerResult<DeleteAgentHarborFsBranchResponse> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let record = state
            .branches
            .remove(id)
            .ok_or_else(|| ServerError::NotFound(format!("branch '{}' not found", id)))?;
        remove_file_if_exists(self.branch_path(&record.local_id))?;
        Self::remove_share_tokens_for_resource(&mut state, ShareScope::Branch, &record.local_id);
        Ok(DeleteAgentHarborFsBranchResponse {
            id: record.local_id,
            deleted: true,
        })
    }

    fn diff_branch(&self, id: &str) -> ServerResult<AgentHarborFsBranchDiffResponse> {
        let branch = {
            let state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            state
                .branches
                .get(id)
                .ok_or_else(|| ServerError::NotFound(format!("branch '{}' not found", id)))?
                .clone()
        };
        let diff = self.diff_snapshots(&branch.head_snapshot_id, &branch.base_snapshot_id)?;

        Ok(AgentHarborFsBranchDiffResponse {
            subject: Self::to_branch_reference(&branch),
            from: diff.from,
            to: diff.to,
            diff: diff.diff,
            stat: diff.stat,
            files_changed: diff.files_changed,
            lines_added: diff.lines_added,
            lines_removed: diff.lines_removed,
            files: diff.files,
        })
    }

    fn read_branch_file(&self, id: &str, path: &str) -> ServerResult<AgentHarborFsFileContent> {
        let _ = safe_agentharborfs_snapshot_relative_path(path)?;
        let branch = {
            let state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            state
                .branches
                .get(id)
                .ok_or_else(|| ServerError::NotFound(format!("branch '{}' not found", id)))?
                .clone()
        };
        self.read_snapshot_file(&branch.head_snapshot_id, path)
    }

    fn write_branch_file(
        &self,
        id: &str,
        path: &str,
        bytes: Vec<u8>,
        expected_head: Option<&str>,
    ) -> ServerResult<BranchFsMutationResponse> {
        self.mutate_local_branch_head(
            id,
            expected_head,
            BranchMutation::WriteFile {
                path: safe_agentharborfs_snapshot_relative_path(path)?,
                bytes,
            },
        )
    }

    fn create_branch_directory(
        &self,
        id: &str,
        path: &str,
        expected_head: Option<&str>,
    ) -> ServerResult<BranchFsMutationResponse> {
        self.mutate_local_branch_head(
            id,
            expected_head,
            BranchMutation::CreateDirectory {
                path: safe_agentharborfs_snapshot_relative_path(path)?,
            },
        )
    }

    fn delete_branch_path(
        &self,
        id: &str,
        path: &str,
        expected_head: Option<&str>,
    ) -> ServerResult<BranchFsMutationResponse> {
        self.mutate_local_branch_head(
            id,
            expected_head,
            BranchMutation::Delete {
                path: safe_agentharborfs_snapshot_relative_path(path)?,
            },
        )
    }

    fn move_branch_path(
        &self,
        id: &str,
        from: &str,
        to: &str,
        overwrite: bool,
        expected_head: Option<&str>,
    ) -> ServerResult<BranchFsMutationResponse> {
        self.mutate_local_branch_head(
            id,
            expected_head,
            BranchMutation::Move {
                from: safe_agentharborfs_snapshot_relative_path(from)?,
                to: safe_agentharborfs_snapshot_relative_path(to)?,
                overwrite,
            },
        )
    }

    fn read_blob(&self, algorithm: &str, hash: &str) -> ServerResult<AgentHarborFsBlobContent> {
        if algorithm != "b3" {
            return Err(ServerError::BadRequest(format!(
                "unsupported AgentHarborFS blob algorithm '{algorithm}'"
            )));
        }
        let bytes = self.cas.read_blob(hash).map_err(|err| map_cas_read_error(err, hash))?;
        Ok(AgentHarborFsBlobContent {
            algorithm: algorithm.to_string(),
            hash: hash.to_string(),
            bytes,
        })
    }

    fn blob_visible_to_tenant(
        &self,
        algorithm: &str,
        hash: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> ServerResult<bool> {
        if algorithm != "b3" {
            return Ok(false);
        }
        let visible_snapshot_ids = {
            let state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            state
                .records
                .values()
                .filter(|record| {
                    Self::tenant_visible(record.org_id.as_deref(), org_id, allow_unscoped)
                })
                .map(|record| record.local_id.clone())
                .collect::<Vec<_>>()
        };

        for snapshot_id in visible_snapshot_ids {
            let manifest = self.manifest_for_snapshot_id(
                "snapshot",
                &snapshot_id,
                &snapshot_id,
                &AgentHarborFsManifestQuery::default(),
            )?;
            if manifest.entries.iter().any(|entry| entry.hash == hash) {
                return Ok(true);
            }
        }

        let imported_runtimes = {
            let state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            state
                .imports
                .values()
                .filter(|imported| {
                    Self::tenant_visible(imported.org_id.as_deref(), org_id, allow_unscoped)
                })
                .map(|imported| imported.runtime.clone())
                .collect::<Vec<_>>()
        };
        // An import's manifest is its uploader's claim: a hash in it is the
        // tenant's only when the import holds the blob (carried it, or fetched
        // and verified it from its source).
        for runtime in imported_runtimes {
            if runtime.holds_manifest_blob(hash)? {
                return Ok(true);
            }
        }

        Ok(false)
    }

    fn branch_manifest(
        &self,
        id: &str,
        query: &AgentHarborFsManifestQuery,
    ) -> ServerResult<AgentHarborFsManifestResponse> {
        if let Some(runtime) = self.import_runtime_for_branch(id)? {
            return runtime.manifest_response(query);
        }

        let branch = {
            let state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            state
                .branches
                .get(id)
                .ok_or_else(|| ServerError::NotFound(format!("branch '{}' not found", id)))?
                .clone()
        };
        self.manifest_for_snapshot_id("branch", id, &branch.head_snapshot_id, query)
    }

    fn snapshot_manifest(
        &self,
        id: &str,
        query: &AgentHarborFsManifestQuery,
    ) -> ServerResult<AgentHarborFsManifestResponse> {
        let local_id = {
            let state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            Self::resolve_local_id_locked(&state, id)?
        };
        self.manifest_for_snapshot_id("snapshot", id, &local_id, query)
    }

    fn branch_status(&self, id: &str) -> ServerResult<AgentHarborFsBranchStatusResponse> {
        if let Some(runtime) = self.import_runtime_for_branch(id)? {
            return runtime.status_response();
        }

        let branch = {
            let state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            state
                .branches
                .get(id)
                .ok_or_else(|| ServerError::NotFound(format!("branch '{}' not found", id)))?
                .clone()
        };
        let query = AgentHarborFsManifestQuery::default();
        let manifest =
            self.manifest_for_snapshot_id("branch", id, &branch.head_snapshot_id, &query)?;
        let files = manifest
            .entries
            .iter()
            .filter(|entry| entry.kind == AgentHarborFsManifestEntryKind::File)
            .count();
        let bytes_total = manifest
            .entries
            .iter()
            .filter(|entry| entry.kind != AgentHarborFsManifestEntryKind::Directory)
            .map(|entry| entry.size)
            .sum();
        let blobs_total = manifest
            .entries
            .iter()
            .filter(|entry| entry.kind != AgentHarborFsManifestEntryKind::Directory)
            .count();

        Ok(AgentHarborFsBranchStatusResponse {
            branch_id: branch.local_id,
            head_snapshot_id: branch.head_snapshot_id,
            source: "local".to_string(),
            writable: true,
            mutation_mode: "local-head".to_string(),
            forked_from: None,
            materialization: AgentHarborFsMaterializationStatus {
                state: "complete".to_string(),
                files_total: files,
                files_materialized: files,
                bytes_total,
                bytes_materialized: bytes_total,
            },
            fetch: AgentHarborFsFetchStatus {
                state: "complete".to_string(),
                blobs_total,
                blobs_fetched: blobs_total,
                bytes_total,
                bytes_fetched: bytes_total,
                missing_blobs: Vec::new(),
            },
            import: None,
        })
    }

    fn create_import(
        &self,
        request: CreateAgentHarborFsImportRequest,
        org_id: Option<String>,
        allow_token_in_url: bool,
    ) -> ServerResult<CreateAgentHarborFsImportResponse> {
        let CreateAgentHarborFsImportRequest {
            url,
            token,
            materialization_mode,
        } = request;
        let mode = materialization_mode.unwrap_or_default();
        let spec = parse_import_url(&url, self.rendezvous_url.as_ref(), allow_token_in_url)?;
        let token = token.or_else(|| spec.token.clone());
        match mode {
            AgentHarborFsImportMaterializationMode::Lazy => {
                self.create_lazy_import(url, spec, token, org_id)
            }
            AgentHarborFsImportMaterializationMode::FullAhr => {
                self.create_full_ahr_import(url, spec, token, org_id)
            }
        }
    }

    fn create_import_from_ahr_payload(
        &self,
        payload: AhrSnapshotPayload,
        org_id: Option<String>,
    ) -> ServerResult<CreateAgentHarborFsImportResponse> {
        let branch_id = branch_id_for_ahr_payload(&payload);
        let source_url = format!("agent-harbor://fs/ahr/{}", payload.manifest.manifest_hash);
        let source_base_url = offline_ahr_source_url()?;
        self.create_import_from_ahr_payload_internal(
            payload,
            branch_id,
            source_url,
            source_base_url,
            org_id,
        )
    }

    fn export_branch_ahr(
        &self,
        id: &str,
        include_snapshot: AgentHarborFsAhrIncludeSnapshot,
    ) -> ServerResult<AgentHarborFsAhrExport> {
        let import = self.import_runtime_for_branch(id)?;
        let manifest = self.branch_manifest(id, &AgentHarborFsManifestQuery::default())?;
        self.export_ahr_for_manifest(manifest, include_snapshot, import.as_deref())
    }

    fn export_snapshot_ahr(
        &self,
        id: &str,
        include_snapshot: AgentHarborFsAhrIncludeSnapshot,
    ) -> ServerResult<AgentHarborFsAhrExport> {
        let manifest = self.snapshot_manifest(id, &AgentHarborFsManifestQuery::default())?;
        self.export_ahr_for_manifest(manifest, include_snapshot, None)
    }

    fn delete_import(
        &self,
        import_id: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> ServerResult<DeleteAgentHarborFsImportResponse> {
        let imported = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            let imported = state.imports.get(import_id).ok_or_else(|| {
                ServerError::NotFound(format!("import '{}' not found", import_id))
            })?;
            if !Self::tenant_visible(imported.org_id.as_deref(), org_id, allow_unscoped) {
                return Err(ServerError::NotFound(format!(
                    "import '{}' not found",
                    import_id
                )));
            }
            let imported = state.imports.remove(import_id).ok_or_else(|| {
                ServerError::NotFound(format!("import '{}' not found", import_id))
            })?;
            state.imports_by_branch.remove(&imported.branch_id);
            Self::remove_share_tokens_for_resource(
                &mut state,
                ShareScope::Branch,
                &imported.branch_id,
            );
            imported
        };

        for hash in imported.runtime.manifest_blob_hashes() {
            let _ = self.cas.unpin_blob(&hash, &imported.import_id);
        }
        stop_import_mount(imported._mount_session, &imported.mount_path);
        remove_dir_all_if_exists_retry(
            imported.mount_path.parent().unwrap_or(imported.mount_path.as_path()),
        )?;
        Ok(DeleteAgentHarborFsImportResponse {
            import_id: import_id.to_string(),
            branch_id: imported.branch_id,
            deleted: true,
        })
    }

    fn prefetch_branch(
        &self,
        branch_id: &str,
        request: &AgentHarborFsPrefetchRequest,
    ) -> ServerResult<AgentHarborFsPrefetchResponse> {
        let runtime = self.import_runtime_for_branch(branch_id)?.ok_or_else(|| {
            ServerError::BadRequest(format!("branch '{}' is not imported", branch_id))
        })?;
        runtime.prefetch(request)
    }

    fn create_share(
        &self,
        request: CreateAgentHarborFsShareRequest,
        public_base_url: &Url,
        org_id: Option<String>,
        include_bearer_token_in_url: bool,
    ) -> ServerResult<CreateAgentHarborFsShareResponse> {
        let scope = ShareScope::parse(request.scope.trim())?;
        let identifier = request.identifier.trim();
        if identifier.is_empty() {
            return Err(ServerError::BadRequest(
                "AgentHarborFS share identifier cannot be empty".to_string(),
            ));
        }
        let ttl = parse_share_ttl(&request.ttl)?;
        let now_ms = Self::now_unix_ms();
        let ttl_ms = u64::try_from(ttl.as_millis()).map_err(|_| {
            ServerError::BadRequest("AgentHarborFS share ttl is too large".to_string())
        })?;
        let expires_at_unix_ms = now_ms.checked_add(ttl_ms).ok_or_else(|| {
            ServerError::BadRequest("AgentHarborFS share ttl overflows expiration time".to_string())
        })?;

        match &scope {
            ShareScope::Branch => {
                let _ = self.get_branch(identifier)?;
            }
            ShareScope::Snapshot => {
                let _ = self.get_snapshot(identifier)?;
            }
        }

        let token = generate_share_bearer_token();
        let token_hash = share_token_hash(&token);
        let token_id = share_token_id_from_hash(&token_hash);
        let expires_at =
            Utc.timestamp_millis_opt(expires_at_unix_ms as i64).single().ok_or_else(|| {
                ServerError::Internal("failed to construct share token expiration".to_string())
            })?;
        let url = build_agentharborfs_share_url(
            public_base_url,
            scope.as_str(),
            identifier,
            include_bearer_token_in_url.then_some(token.as_str()),
        )?;
        let record = ShareTokenRecord {
            scope: scope.clone(),
            identifier: identifier.to_string(),
            org_id,
            expires_at_unix_ms,
            revoked: false,
        };
        let mut state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        state.share_token_hashes_by_id.insert(token_id.clone(), token_hash.clone());
        state.share_tokens_by_hash.insert(token_hash, record);
        tracing::info!(
            audit_event = "agentharborfs.share_token_issued",
            token_id = %token_id,
            identifier = %identifier,
            scope = %scope.as_str(),
            ttl_seconds = ttl.as_secs(),
            expires_at = %expires_at.to_rfc3339(),
            "issued AgentHarborFS share capability token"
        );
        Ok(CreateAgentHarborFsShareResponse {
            token_id,
            token,
            identifier: identifier.to_string(),
            scope: scope.as_str().to_string(),
            expires_at,
            url,
        })
    }

    fn revoke_share(
        &self,
        token_id: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> ServerResult<DeleteAgentHarborFsShareResponse> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let token_hash = state
            .share_token_hashes_by_id
            .get(token_id)
            .ok_or_else(|| ServerError::NotFound(format!("share token '{}' not found", token_id)))?
            .clone();
        let record = state.share_tokens_by_hash.get_mut(&token_hash).ok_or_else(|| {
            ServerError::NotFound(format!("share token '{}' not found", token_id))
        })?;
        if !Self::tenant_visible(record.org_id.as_deref(), org_id, allow_unscoped) {
            return Err(ServerError::NotFound(format!(
                "share token '{}' not found",
                token_id
            )));
        }
        record.revoked = true;
        tracing::info!(
            audit_event = "agentharborfs.share_token_revoked",
            token_id = %token_id,
            identifier = %record.identifier,
            scope = %record.scope.as_str(),
            "revoked AgentHarborFS share capability token"
        );
        Ok(DeleteAgentHarborFsShareResponse {
            token_id: token_id.to_string(),
            revoked: true,
        })
    }

    fn authorize_share_manifest(
        &self,
        token: &str,
        source_kind: &str,
        source_id: &str,
    ) -> ServerResult<()> {
        let record = self.valid_share_record(token)?;
        if record.scope.as_str() == source_kind && record.identifier == source_id {
            Ok(())
        } else {
            Err(ServerError::Forbidden(
                "AgentHarborFS share token is not scoped to this manifest".to_string(),
            ))
        }
    }

    fn authorize_share_blob(&self, token: &str, algorithm: &str, hash: &str) -> ServerResult<()> {
        if algorithm != "b3" {
            return Err(ServerError::BadRequest(format!(
                "unsupported AgentHarborFS blob algorithm '{algorithm}'"
            )));
        }
        let record = self.valid_share_record(token)?;
        if record.scope == ShareScope::Branch {
            if let Some(runtime) = self.import_runtime_for_branch(&record.identifier)? {
                // As for the tenant's own blob route: a share of an import
                // grants only the blobs the import holds.
                return if runtime.holds_manifest_blob(hash)? {
                    Ok(())
                } else {
                    Err(ServerError::Forbidden(
                        "AgentHarborFS share token is not scoped to this blob".to_string(),
                    ))
                };
            }
        }
        let query = AgentHarborFsManifestQuery::default();
        let manifest = match record.scope {
            ShareScope::Branch => self.branch_manifest(&record.identifier, &query)?,
            ShareScope::Snapshot => self.snapshot_manifest(&record.identifier, &query)?,
        };
        let allowed = manifest.entries.iter().any(|entry| {
            entry.kind != AgentHarborFsManifestEntryKind::Directory && entry.hash == hash
        });
        if allowed {
            Ok(())
        } else {
            Err(ServerError::Forbidden(
                "AgentHarborFS share token is not scoped to this blob".to_string(),
            ))
        }
    }
}

impl AgentHarborFsSnapshotService {
    fn create_lazy_import(
        &self,
        source_url: String,
        spec: ParsedImportUrl,
        token: Option<String>,
        org_id: Option<String>,
    ) -> ServerResult<CreateAgentHarborFsImportResponse> {
        let import_id = Uuid::new_v4().to_string();
        let local_branch_id =
            Self::local_import_branch_id(&spec.local_branch_id, org_id.as_deref(), &import_id);
        {
            let state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            Self::ensure_import_branch_id_available_locked(&state, &local_branch_id)?;
        }
        let manifest = fetch_source_manifest(
            &spec.source_base_url,
            &spec.source_kind,
            &spec.source_id,
            &token,
            spec.source_host_id.as_deref(),
            spec.proxy_mode.as_deref(),
        )?;
        let mount_path = self.import_mount_path(&import_id);
        remove_dir_all_if_exists(mount_path.parent().unwrap_or(&mount_path))?;
        fs::create_dir_all(&mount_path).map_err(|err| {
            ServerError::Internal(format!(
                "failed to create AgentHarborFS import mount '{}': {err}",
                mount_path.display()
            ))
        })?;

        let runtime = Arc::new(ImportedBranchRuntime::new(ImportedBranchRuntimeConfig {
            import_id: import_id.clone(),
            branch_id: local_branch_id.clone(),
            source_base_url: spec.source_base_url,
            ahr_offline_source: false,
            token,
            source_host_id: spec.source_host_id.clone(),
            proxy_mode: spec.proxy_mode.clone(),
            blob_trust: ImportBlobTrust::for_import(org_id.as_deref(), BTreeSet::new()),
            manifest,
            cas: self.cas.clone(),
        })?);
        let mount_session = spawn_import_mount(runtime.clone(), &mount_path)?;
        let imported = ImportedBranch {
            import_id: import_id.clone(),
            branch_id: local_branch_id.clone(),
            org_id,
            mount_path: mount_path.clone(),
            runtime,
            _mount_session: mount_session,
        };

        let mut state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        Self::ensure_import_branch_id_available_locked(&state, &local_branch_id)?;
        state.imports_by_branch.insert(local_branch_id.clone(), import_id.clone());
        state.imports.insert(import_id.clone(), imported);

        Ok(CreateAgentHarborFsImportResponse {
            import_id,
            branch_id: local_branch_id,
            mount_path: mount_path.to_string_lossy().to_string(),
            source_url,
        })
    }

    fn create_full_ahr_import(
        &self,
        source_url: String,
        spec: ParsedImportUrl,
        token: Option<String>,
        org_id: Option<String>,
    ) -> ServerResult<CreateAgentHarborFsImportResponse> {
        let payload = self.fetch_source_ahr_payload(&spec, &token)?;
        validate_full_ahr_payload(&payload)?;
        self.create_import_from_ahr_payload_internal(
            payload,
            spec.local_branch_id,
            source_url,
            spec.source_base_url,
            org_id,
        )
    }

    fn create_import_from_ahr_payload_internal(
        &self,
        payload: AhrSnapshotPayload,
        branch_id: String,
        source_url: String,
        source_base_url: Url,
        org_id: Option<String>,
    ) -> ServerResult<CreateAgentHarborFsImportResponse> {
        let prepared =
            self.prepare_ahr_import(payload, branch_id, source_url, source_base_url, org_id)?;
        let mount_session = spawn_import_mount(prepared.runtime.clone(), &prepared.mount_path)?;
        self.register_import(prepared, mount_session)
    }

    /// Everything an AHR payload import does before its filesystem is mounted:
    /// store and verify the payload's blobs, and build the import's runtime over
    /// its manifest.
    fn prepare_ahr_import(
        &self,
        payload: AhrSnapshotPayload,
        branch_id: String,
        source_url: String,
        source_base_url: Url,
        org_id: Option<String>,
    ) -> ServerResult<PreparedImport> {
        let import_id = Uuid::new_v4().to_string();
        let local_branch_id =
            Self::local_import_branch_id(&branch_id, org_id.as_deref(), &import_id);
        {
            let state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            Self::ensure_import_branch_id_available_locked(&state, &local_branch_id)?;
        }
        // A manifest that is not a tree is refused before any of its blobs is
        // stored or pinned (`ImportedBranchRuntime::new` checks it again for
        // every import kind).
        validate_import_manifest_shape(&payload.manifest)?;
        // The blobs this upload proves it holds: each one is stored and
        // verified against its own hash, and only those count as the import's.
        let mut carried = BTreeSet::new();
        for blob in payload.blobs.values() {
            if blob.algorithm != "b3" {
                return Err(ServerError::BadRequest(format!(
                    "unsupported AHR snapshot blob algorithm '{}'",
                    blob.algorithm
                )));
            }
            let write = self
                .cas
                .write_blob(
                    &blob.bytes,
                    BlobOrigin::Imported {
                        imported_at: SystemTime::now(),
                    },
                )
                .map_err(|err| {
                    ServerError::Internal(format!("failed to store AHR snapshot blob: {err}"))
                })?;
            if write.hash != blob.hash {
                return Err(ServerError::BadRequest(format!(
                    "AHR snapshot blob '{}' failed verification: computed {}",
                    blob.hash, write.hash
                )));
            }
            carried.insert(write.hash);
        }

        for hash in &carried {
            self.cas.pin_blob(hash, &import_id).map_err(|err| {
                ServerError::Internal(format!("failed to pin AHR snapshot blob: {err}"))
            })?;
        }

        let read_evidence = payload.read_evidence.clone();
        let mount_path = self.import_mount_path(&import_id);
        remove_dir_all_if_exists(mount_path.parent().unwrap_or(&mount_path))?;
        fs::create_dir_all(&mount_path).map_err(|err| {
            ServerError::Internal(format!(
                "failed to create AgentHarborFS AHR import mount '{}': {err}",
                mount_path.display()
            ))
        })?;

        let runtime = Arc::new(ImportedBranchRuntime::new(ImportedBranchRuntimeConfig {
            import_id: import_id.clone(),
            branch_id: local_branch_id.clone(),
            source_base_url,
            ahr_offline_source: true,
            token: None,
            source_host_id: None,
            proxy_mode: None,
            manifest: payload.manifest,
            cas: self.cas.clone(),
            blob_trust: ImportBlobTrust::for_import(org_id.as_deref(), carried),
        })?);
        runtime.set_snapshot_index_evidence(
            read_evidence.index_entries,
            read_evidence.indexed_blob_reads,
        );
        Ok(PreparedImport {
            import_id,
            branch_id: local_branch_id,
            org_id,
            mount_path,
            source_url,
            runtime,
        })
    }

    /// Make a prepared import visible under its branch id, once its filesystem
    /// is mounted.
    fn register_import(
        &self,
        prepared: PreparedImport,
        mount_session: ImportMountSession,
    ) -> ServerResult<CreateAgentHarborFsImportResponse> {
        let PreparedImport {
            import_id,
            branch_id,
            org_id,
            mount_path,
            source_url,
            runtime,
        } = prepared;
        let imported = ImportedBranch {
            import_id: import_id.clone(),
            branch_id: branch_id.clone(),
            org_id,
            mount_path: mount_path.clone(),
            runtime,
            _mount_session: mount_session,
        };

        let mut state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        Self::ensure_import_branch_id_available_locked(&state, &branch_id)?;
        state.imports_by_branch.insert(branch_id.clone(), import_id.clone());
        state.imports.insert(import_id.clone(), imported);

        Ok(CreateAgentHarborFsImportResponse {
            import_id,
            branch_id,
            mount_path: mount_path.to_string_lossy().to_string(),
            source_url,
        })
    }

    fn fetch_source_ahr_payload(
        &self,
        spec: &ParsedImportUrl,
        token: &Option<String>,
    ) -> ServerResult<AhrSnapshotPayload> {
        let mut url = spec
            .source_base_url
            .join(&spec.source_kind.ahr_path(&spec.source_id))
            .map_err(|err| {
                ServerError::BadRequest(format!("invalid AgentHarborFS source AHR URL: {err}"))
            })?;
        url.query_pairs_mut().append_pair(
            "includeSnapshot",
            AgentHarborFsAhrIncludeSnapshot::Full.as_str(),
        );
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|err| {
                ServerError::Internal(format!(
                    "failed to create AgentHarborFS AHR import client: {err}"
                ))
            })?;
        let request = import_fetch_request(
            client.get(url).header("Accept", "application/vnd.ah.ahr"),
            token.as_deref(),
            spec.source_host_id.as_deref(),
            spec.proxy_mode.as_deref(),
        );
        let response = request.send().map_err(|err| {
            ServerError::Internal(format!("failed to fetch AgentHarborFS source AHR: {err:?}"))
        })?;
        if !response.status().is_success() {
            return Err(ServerError::Internal(format!(
                "AgentHarborFS source AHR fetch failed with status {}",
                response.status()
            )));
        }
        let bytes = response.bytes().map_err(|err| {
            ServerError::Internal(format!(
                "failed to read AgentHarborFS source AHR response: {err}"
            ))
        })?;

        let tmp_dir = self.storage_root.join("tmp");
        fs::create_dir_all(&tmp_dir).map_err(|err| {
            ServerError::Internal(format!(
                "failed to create AgentHarborFS AHR import temp directory: {err}"
            ))
        })?;
        let temp = tempfile::NamedTempFile::new_in(&tmp_dir).map_err(|err| {
            ServerError::Internal(format!(
                "failed to create AgentHarborFS AHR import file: {err}"
            ))
        })?;
        fs::write(temp.path(), &bytes).map_err(|err| {
            ServerError::Internal(format!(
                "failed to stage AgentHarborFS source AHR payload: {err}"
            ))
        })?;
        AhrSnapshotPayloadReader::new(temp.path())
            .read_payload()
            .map_err(|err| {
                ServerError::Internal(format!(
                    "failed to read AgentHarborFS source AHR payload: {err}"
                ))
            })?
            .ok_or_else(|| {
                ServerError::Internal(
                    "AgentHarborFS source AHR does not contain a SNAPSHOT_MANIFEST payload"
                        .to_string(),
                )
            })
    }
}

#[derive(Debug)]
struct ParsedImportUrl {
    source_kind: ImportSourceKind,
    source_id: String,
    local_branch_id: String,
    source_base_url: Url,
    token: Option<String>,
    source_host_id: Option<String>,
    proxy_mode: Option<String>,
}

#[derive(Debug, Clone, Copy)]
enum ImportSourceKind {
    Branch,
    Snapshot,
}

impl ImportSourceKind {
    fn manifest_path(self, source_id: &str) -> String {
        match self {
            Self::Branch => format!("/api/v1/agentharborfs/branches/{source_id}/manifest"),
            Self::Snapshot => format!("/api/v1/agentharborfs/snapshots/{source_id}/manifest"),
        }
    }

    fn ahr_path(self, source_id: &str) -> String {
        match self {
            Self::Branch => format!("/api/v1/agentharborfs/branches/{source_id}/ahr"),
            Self::Snapshot => format!("/api/v1/agentharborfs/snapshots/{source_id}/ahr"),
        }
    }
}

fn branch_id_for_ahr_payload(payload: &AhrSnapshotPayload) -> String {
    if payload.manifest.source_kind == "branch" {
        payload.manifest.source_id.clone()
    } else {
        format!("snapshot-{}", payload.manifest.snapshot_id)
    }
}

fn offline_ahr_source_url() -> ServerResult<Url> {
    Url::parse("http://127.0.0.1:9").map_err(|err| {
        ServerError::Internal(format!("failed to construct offline AHR source URL: {err}"))
    })
}

fn validate_full_ahr_payload(payload: &AhrSnapshotPayload) -> ServerResult<()> {
    let missing = payload
        .manifest
        .entries
        .iter()
        .filter(|entry| entry.kind != AgentHarborFsManifestEntryKind::Directory)
        .filter(|entry| !payload.blobs.contains_key(&entry.hash))
        .map(|entry| format!("{} ({})", entry.path, entry.hash))
        .collect::<Vec<_>>();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(ServerError::Internal(format!(
            "AgentHarborFS source full AHR omitted {} manifest blob(s): {}",
            missing.len(),
            missing.join(", ")
        )))
    }
}

#[derive(Debug, Clone, Deserialize)]
struct RendezvousHostResponse {
    #[serde(alias = "baseUrl", alias = "base_url")]
    endpoint: Option<String>,
    #[serde(
        default,
        alias = "bearerToken",
        alias = "bearer_token",
        alias = "authToken",
        alias = "auth_token"
    )]
    token: Option<String>,
    #[serde(default)]
    proxy: Option<RendezvousProxyResponse>,
    #[serde(default, alias = "proxyEndpoint", alias = "proxy_endpoint")]
    proxy_endpoint: Option<String>,
    #[serde(default, alias = "proxyMode", alias = "proxy_mode")]
    proxy_mode: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RendezvousProxyResponse {
    #[serde(alias = "baseUrl", alias = "base_url")]
    endpoint: Option<String>,
    #[serde(default, alias = "mode")]
    proxy_mode: Option<String>,
    #[serde(
        default,
        alias = "bearerToken",
        alias = "bearer_token",
        alias = "authToken",
        alias = "auth_token"
    )]
    token: Option<String>,
    #[serde(default, alias = "sourceHostId", alias = "source_host_id")]
    source_host_id: Option<String>,
}

#[derive(Debug)]
struct ResolvedImportHost {
    source_base_url: Url,
    token: Option<String>,
    source_host_id: Option<String>,
    proxy_mode: Option<String>,
}

fn parse_import_url(
    value: &str,
    rendezvous_url: Option<&Url>,
    allow_token_in_url: bool,
) -> ServerResult<ParsedImportUrl> {
    let url = Url::parse(value).map_err(|err| {
        ServerError::BadRequest(format!("invalid AgentHarborFS import URL: {err}"))
    })?;
    if url.scheme() != "agent-harbor" || url.host_str() != Some("fs") {
        return Err(ServerError::BadRequest(
            "AgentHarborFS imports currently require agent-harbor://fs/branch/<id>?host=<loopback-http-base> or agent-harbor://fs/snapshot/<id>?host=<loopback-http-base>"
                .to_string(),
        ));
    }
    let mut segments = url.path_segments().ok_or_else(|| {
        ServerError::BadRequest("AgentHarborFS import URL path is empty".to_string())
    })?;
    let source_kind = match segments.next() {
        Some("branch") => ImportSourceKind::Branch,
        Some("snapshot") => ImportSourceKind::Snapshot,
        _ => {
            return Err(ServerError::BadRequest(
                "only agent-harbor://fs/branch/<id> and agent-harbor://fs/snapshot/<id> imports are supported".to_string(),
            ));
        }
    };
    let source_id = segments
        .next()
        .filter(|segment| !segment.is_empty())
        .ok_or_else(|| {
            ServerError::BadRequest("AgentHarborFS import URL is missing source id".to_string())
        })?
        .to_string();
    if segments.next().is_some() {
        return Err(ServerError::BadRequest(
            "AgentHarborFS import URL must identify exactly one branch or snapshot id".to_string(),
        ));
    }
    let source_base = url
        .query_pairs()
        .find_map(|(key, value)| (key == "host").then(|| value.into_owned()))
        .ok_or_else(|| {
            ServerError::BadRequest(
                "AgentHarborFS import URL is missing host query parameter".to_string(),
            )
        })?;
    let resolved_host = resolve_import_host(&source_base, rendezvous_url)?;
    let url_token = allow_token_in_url
        .then(|| {
            url.query_pairs()
                .find_map(|(key, value)| (key == "token").then(|| value.into_owned()))
        })
        .flatten();
    let token = url_token.or(resolved_host.token);

    let local_branch_id = match source_kind {
        ImportSourceKind::Branch => source_id.clone(),
        ImportSourceKind::Snapshot => format!("snapshot-{source_id}"),
    };

    Ok(ParsedImportUrl {
        source_kind,
        source_id,
        local_branch_id,
        source_base_url: resolved_host.source_base_url,
        token,
        source_host_id: resolved_host.source_host_id,
        proxy_mode: resolved_host.proxy_mode,
    })
}

fn resolve_import_host(
    host: &str,
    rendezvous_url: Option<&Url>,
) -> ServerResult<ResolvedImportHost> {
    match Url::parse(host) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => {
            validate_loopback_http_base(&url)?;
            Ok(ResolvedImportHost {
                source_base_url: url,
                token: None,
                source_host_id: None,
                proxy_mode: None,
            })
        }
        Ok(url) => Err(ServerError::BadRequest(format!(
            "AgentHarborFS import host URL must use http or https, got '{}'",
            url.scheme()
        ))),
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            let Some(rendezvous_url) = rendezvous_url else {
                return Err(ServerError::BadRequest(
                    "AgentHarborFS import host is a rendezvous host id, but rendezvous.url is not configured; run `ah config set rendezvous.url <url>`"
                        .to_string(),
                ));
            };
            resolve_rendezvous_host(rendezvous_url, host)
        }
        Err(err) => Err(ServerError::BadRequest(format!(
            "invalid AgentHarborFS import host URL or host id: {err}"
        ))),
    }
}

fn parse_rendezvous_url(value: &str) -> ServerResult<Url> {
    let url = Url::parse(value)
        .map_err(|err| ServerError::BadRequest(format!("invalid rendezvous.url: {err}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ServerError::BadRequest(
            "rendezvous.url must use http or https".to_string(),
        ));
    }
    if url.host_str().is_none() {
        return Err(ServerError::BadRequest(
            "rendezvous.url must include a host".to_string(),
        ));
    }
    Ok(url)
}

fn validate_rendezvous_host_id(host_id: &str) -> ServerResult<()> {
    if host_id.is_empty()
        || host_id.len() > 253
        || !host_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(ServerError::BadRequest(format!(
            "AgentHarborFS rendezvous host id '{}' is invalid",
            host_id
        )));
    }
    Ok(())
}

fn resolve_rendezvous_host(
    rendezvous_url: &Url,
    host_id: &str,
) -> ServerResult<ResolvedImportHost> {
    validate_rendezvous_host_id(host_id)?;
    let mut base = rendezvous_url.to_string();
    if !base.ends_with('/') {
        base.push('/');
    }
    let lookup_url = Url::parse(&base)
        .and_then(|base| base.join(&format!("hosts/{host_id}")))
        .map_err(|err| ServerError::BadRequest(format!("invalid rendezvous lookup URL: {err}")))?;
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|err| {
            ServerError::Internal(format!(
                "failed to create rendezvous directory client: {err}"
            ))
        })?;
    let response = client.get(lookup_url).send().map_err(|err| {
        ServerError::Internal(format!(
            "failed to resolve AgentHarborFS rendezvous host '{host_id}': {err}"
        ))
    })?;
    if !response.status().is_success() {
        return Err(ServerError::Internal(format!(
            "AgentHarborFS rendezvous lookup for host '{}' failed with status {}",
            host_id,
            response.status()
        )));
    }
    let directory = response.json::<RendezvousHostResponse>().map_err(|err| {
        ServerError::Internal(format!(
            "failed to decode AgentHarborFS rendezvous host '{host_id}' response: {err}"
        ))
    })?;
    resolved_import_host_from_directory(host_id, directory)
}

fn resolved_import_host_from_directory(
    host_id: &str,
    directory: RendezvousHostResponse,
) -> ServerResult<ResolvedImportHost> {
    if let Some(proxy) = directory.proxy {
        let endpoint = proxy.endpoint.or(directory.proxy_endpoint).ok_or_else(|| {
            ServerError::Internal(format!(
                "AgentHarborFS rendezvous host '{host_id}' proxy response is missing endpoint"
            ))
        })?;
        return Ok(ResolvedImportHost {
            source_base_url: parse_rendezvous_endpoint(host_id, &endpoint)?,
            token: proxy.token.or(directory.token),
            source_host_id: Some(proxy.source_host_id.unwrap_or_else(|| host_id.to_string())),
            proxy_mode: proxy
                .proxy_mode
                .or(directory.proxy_mode)
                .or_else(|| Some("proxy".to_string())),
        });
    }

    if let Some(endpoint) = directory.proxy_endpoint {
        return Ok(ResolvedImportHost {
            source_base_url: parse_rendezvous_endpoint(host_id, &endpoint)?,
            token: directory.token,
            source_host_id: Some(host_id.to_string()),
            proxy_mode: directory.proxy_mode.or_else(|| Some("proxy".to_string())),
        });
    }

    let endpoint = directory.endpoint.ok_or_else(|| {
        ServerError::Internal(format!(
            "AgentHarborFS rendezvous host '{host_id}' response is missing endpoint"
        ))
    })?;
    Ok(ResolvedImportHost {
        source_base_url: parse_rendezvous_endpoint(host_id, &endpoint)?,
        token: directory.token,
        source_host_id: None,
        proxy_mode: None,
    })
}

fn parse_rendezvous_endpoint(host_id: &str, endpoint: &str) -> ServerResult<Url> {
    let url = Url::parse(endpoint).map_err(|err| {
        ServerError::Internal(format!(
            "AgentHarborFS rendezvous host '{host_id}' returned invalid endpoint: {err}"
        ))
    })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ServerError::Internal(format!(
            "AgentHarborFS rendezvous host '{host_id}' returned non-HTTP endpoint"
        )));
    }
    Ok(url)
}

fn validate_loopback_http_base(url: &Url) -> ServerResult<()> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ServerError::BadRequest(
            "AgentHarborFS import host must be an HTTP loopback URL".to_string(),
        ));
    }
    let Some(host) = url.host_str() else {
        return Err(ServerError::BadRequest(
            "AgentHarborFS import host must include a host".to_string(),
        ));
    };
    let is_loopback = host == "localhost"
        || host == "127.0.0.1"
        || host == "::1"
        || host.parse::<std::net::IpAddr>().is_ok_and(|addr| addr.is_loopback());
    if !is_loopback {
        return Err(ServerError::Forbidden(
            "M30 AgentHarborFS imports only allow loopback HTTP hosts".to_string(),
        ));
    }
    Ok(())
}

fn fetch_source_manifest(
    source_base_url: &Url,
    source_kind: &ImportSourceKind,
    source_id: &str,
    token: &Option<String>,
    source_host_id: Option<&str>,
    proxy_mode: Option<&str>,
) -> ServerResult<AgentHarborFsManifestResponse> {
    let url = source_base_url.join(&source_kind.manifest_path(source_id)).map_err(|err| {
        ServerError::BadRequest(format!("invalid AgentHarborFS source URL: {err}"))
    })?;
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|err| {
            ServerError::Internal(format!(
                "failed to create AgentHarborFS import client: {err}"
            ))
        })?;
    let request = import_fetch_request(
        client.get(url),
        token.as_deref(),
        source_host_id,
        proxy_mode,
    );
    let response = request.send().map_err(|err| {
        ServerError::Internal(format!(
            "failed to fetch AgentHarborFS source manifest: {err:?}"
        ))
    })?;
    if !response.status().is_success() {
        return Err(ServerError::Internal(format!(
            "AgentHarborFS source manifest fetch failed with status {}",
            response.status()
        )));
    }
    response.json::<AgentHarborFsManifestResponse>().map_err(|err| {
        ServerError::Internal(format!(
            "failed to decode AgentHarborFS source manifest: {err}"
        ))
    })
}

fn import_fetch_request(
    mut request: reqwest::blocking::RequestBuilder,
    token: Option<&str>,
    source_host_id: Option<&str>,
    proxy_mode: Option<&str>,
) -> reqwest::blocking::RequestBuilder {
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(source_host_id) = source_host_id {
        request = request.header("X-Agent-Harbor-Source-Host", source_host_id);
    }
    if let Some(proxy_mode) = proxy_mode {
        request = request.header("X-Agent-Harbor-Proxy-Mode", proxy_mode);
    }
    request
}

fn spawn_import_mount(
    runtime: Arc<ImportedBranchRuntime>,
    mount_path: &Path,
) -> ServerResult<ImportMountSession> {
    spawn_import_mount_platform(runtime, mount_path)
}

/// Returns whether the current host can run AgentHarborFS import FUSE mounts.
///
/// macOS support depends on macFUSE's system extension being installed and
/// loaded. On modern macOS this is an explicit host setup step and attempting
/// the mount when it is not ready can block inside the macFUSE mount helper
/// before our filesystem receives any request. Tests use this to record a
/// tracked prerequisite skip instead of hanging on machines without macFUSE.
pub fn agentharborfs_import_mounts_available() -> bool {
    agentharborfs_import_mounts_available_platform()
}

fn stop_import_mount(session: ImportMountSession, mount_path: &Path) {
    stop_import_mount_platform(session, mount_path);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn spawn_import_mount_platform(
    runtime: Arc<ImportedBranchRuntime>,
    mount_path: &Path,
) -> ServerResult<ImportMountSession> {
    // Prefer a real FUSE mount when `fuser` is compiled in and a FUSE host is
    // available. On macOS this whole branch is compiled out unless the
    // `agentharborfs-import-fuse` feature is enabled (see build.rs `agentharborfs_fuse`), so
    // the shipped app never links macFUSE and always takes the fallback below.
    #[cfg(agentharborfs_fuse)]
    if agentharborfs_import_mounts_available() {
        let options = [
            fuser::MountOption::FSName("agentharborfs-import".to_string()),
            // ImportedBranchFs enforces read-only opens itself. Avoid AutoUnmount
            // here because this fuser fork injects allow_other for auto-unmount
            // mounts, and macFUSE/libfuse2 can block indefinitely in
            // fuse_kern_mount before the filesystem starts serving requests. Import
            // mounts are explicitly unmounted when an import is deleted or when the
            // snapshot service is dropped.
        ];
        return fuser::spawn_mount2(ImportedBranchFs { runtime }, mount_path, &options)
            .map(ImportMountSession::Fuse)
            .map_err(|err| {
                ServerError::Internal(format!(
                    "failed to mount AgentHarborFS import at '{}': {err}",
                    mount_path.display()
                ))
            });
    }

    // Fallback: FUSE is unavailable (macFUSE not loaded) or not compiled in (the
    // default on macOS). Materialize a static directory tree when the manifest
    // allows it.
    if runtime.can_materialize_static_tree()? {
        materialize_static_import_tree(runtime, mount_path)?;
        return Ok(ImportMountSession::MaterializedDirectory);
    }
    Err(ServerError::Internal(
        "AgentHarborFS lazy import mounts require FUSE (a loaded macFUSE system extension on macOS, \
         or the agentharborfs-import-fuse build feature) and this manifest is not eligible for the \
         static materialization fallback"
            .to_string(),
    ))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn materialize_static_import_tree(
    runtime: Arc<ImportedBranchRuntime>,
    mount_path: &Path,
) -> ServerResult<()> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    fs::create_dir_all(mount_path).map_err(|err| {
        ServerError::Internal(format!(
            "failed to create AgentHarborFS static import root '{}': {err}",
            mount_path.display()
        ))
    })?;

    let mut dirs = Vec::<(PathBuf, u32)>::new();
    let mut entries = runtime.manifest.entries.clone();
    entries.sort_by_key(|entry| (entry.path.matches('/').count(), entry.path.clone()));

    for entry in entries {
        let relative = normalize_manifest_entry_path(&entry.path)?;
        let target = mount_path.join(&relative);
        match entry.kind {
            AgentHarborFsManifestEntryKind::Directory => {
                create_static_import_dir(mount_path, Path::new(&relative))?;
                dirs.push((target, readonly_dir_mode(entry.mode)));
            }
            AgentHarborFsManifestEntryKind::File => {
                if let Some(parent) = Path::new(&relative).parent() {
                    create_static_import_dir(mount_path, parent)?;
                }
                let bytes = runtime.fetch_verified_blob(&entry)?;
                // `create_new` (O_CREAT|O_EXCL) never follows a link already at
                // the target, and `create_static_import_dir` created every
                // ancestor as a directory without following a link.
                // `validate_import_manifest_shape` already refused a manifest
                // that puts an entry under a symlink entry; these keep a write
                // from leaving the mount even when the filesystem resolves a
                // path the manifest check could not see as the same entry.
                let mut file =
                    fs::OpenOptions::new().write(true).create_new(true).open(&target).map_err(
                        |err| {
                            ServerError::Internal(format!(
                                "failed to create AgentHarborFS static import file '{}': {err}",
                                target.display()
                            ))
                        },
                    )?;
                std::io::Write::write_all(&mut file, &bytes).map_err(|err| {
                    ServerError::Internal(format!(
                        "failed to write AgentHarborFS static import file '{}': {err}",
                        target.display()
                    ))
                })?;
                fs::set_permissions(
                    &target,
                    fs::Permissions::from_mode(readonly_file_mode(entry.mode)),
                )
                .map_err(|err| {
                    ServerError::Internal(format!(
                        "failed to set AgentHarborFS static import file permissions '{}': {err}",
                        target.display()
                    ))
                })?;
            }
            AgentHarborFsManifestEntryKind::Symlink => {
                if let Some(parent) = Path::new(&relative).parent() {
                    create_static_import_dir(mount_path, parent)?;
                }
                let bytes = runtime.fetch_verified_blob(&entry)?;
                std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(&bytes), &target).map_err(
                    |err| {
                        ServerError::Internal(format!(
                            "failed to create AgentHarborFS static import symlink '{}': {err}",
                            target.display()
                        ))
                    },
                )?;
            }
        }
    }

    dirs.sort_by_key(|(path, _)| std::cmp::Reverse(path.components().count()));
    for (path, mode) in dirs {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).map_err(|err| {
            ServerError::Internal(format!(
                "failed to set AgentHarborFS static import directory permissions '{}': {err}",
                path.display()
            ))
        })?;
    }
    Ok(())
}

/// Create the directory `relative` of a static import under `root`, one
/// component at a time, and refuse any component that already exists as
/// anything but a real directory.
///
/// [`validate_import_manifest_shape`] refuses an entry under a symlink entry by
/// comparing manifest paths exactly, but a filesystem can resolve two
/// spellings to one directory entry. On a case-insensitive filesystem, the
/// macOS default and the host where this fallback runs, a symlink entry `A`
/// and a file entry `a/x` pass that check, and `fs::create_dir_all` would then
/// accept `a` (the link, followed) and the file would be written wherever `A`
/// points. `fs::symlink_metadata` is `lstat(2)`: it describes a link itself,
/// never its target, so a link reached under any spelling is refused here. A
/// missing component is created with `fs::create_dir` (`mkdir(2)`), which fails
/// on anything already at that name rather than following it. Nothing else
/// writes into a static import while it is materialized.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn create_static_import_dir(root: &Path, relative: &Path) -> ServerResult<()> {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(ServerError::BadRequest(format!(
                "invalid AgentHarborFS import path '{}'",
                relative.display()
            )));
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => {
                return Err(ServerError::BadRequest(format!(
                    "AgentHarborFS import path '{}' passes through '{}', which is not a \
                     directory of the import",
                    relative.display(),
                    current.display()
                )));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|err| {
                    ServerError::Internal(format!(
                        "failed to create AgentHarborFS static import directory '{}': {err}",
                        current.display()
                    ))
                })?;
            }
            Err(err) => {
                return Err(ServerError::Internal(format!(
                    "failed to inspect AgentHarborFS static import path '{}': {err}",
                    current.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn readonly_file_mode(mode: u32) -> u32 {
    let mut mode = mode & 0o777;
    if mode == 0 {
        mode = 0o444;
    }
    mode &= !0o222;
    if mode & 0o444 == 0 {
        mode |= 0o444;
    }
    mode
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn readonly_dir_mode(mode: u32) -> u32 {
    let mut mode = mode & 0o777;
    if mode == 0 {
        mode = 0o755;
    }
    mode |= 0o555;
    mode & !0o222
}

#[cfg(all(target_os = "macos", agentharborfs_fuse))]
fn agentharborfs_import_mounts_available_platform() -> bool {
    macos_command_output_contains_macfuse("kmutil", &["showloaded"])
        || macos_command_output_contains_macfuse("kextstat", &[])
}

// macOS without the agentharborfs-import-fuse feature: FUSE is not compiled in, so
// lazy import mounts are never available (callers fall back to materialization).
#[cfg(all(target_os = "macos", not(agentharborfs_fuse)))]
fn agentharborfs_import_mounts_available_platform() -> bool {
    false
}

#[cfg(all(target_os = "macos", agentharborfs_fuse))]
fn macos_command_output_contains_macfuse(program: &str, args: &[&str]) -> bool {
    use ah_process_output::ReliableOutput;
    Command::new(program)
        .args(args)
        .reliable_output()
        .map(|output| {
            macos_loaded_extensions_include_macfuse(&String::from_utf8_lossy(&output.stdout))
        })
        .unwrap_or(false)
}

#[cfg(all(target_os = "macos", any(agentharborfs_fuse, test)))]
fn macos_loaded_extensions_include_macfuse(output: &str) -> bool {
    let output = output.to_ascii_lowercase();
    output.contains("macfuse") || output.contains("osxfuse")
}

#[cfg(not(target_os = "macos"))]
fn agentharborfs_import_mounts_available_platform() -> bool {
    true
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn stop_import_mount_platform(session: ImportMountSession, mount_path: &Path) {
    match session {
        #[cfg(agentharborfs_fuse)]
        ImportMountSession::Fuse(session) => {
            unmount_import_path(mount_path);
            drop(session);
        }
        ImportMountSession::MaterializedDirectory => {}
    }
    // `mount_path` is only read on the FUSE unmount path.
    #[cfg(not(agentharborfs_fuse))]
    let _ = mount_path;
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn spawn_import_mount_platform(
    _runtime: Arc<ImportedBranchRuntime>,
    _mount_path: &Path,
) -> ServerResult<ImportMountSession> {
    Err(ServerError::NotImplemented(
        "AgentHarborFS import filesystem mounts are implemented on Linux and macOS".to_string(),
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn stop_import_mount_platform(_session: ImportMountSession, _mount_path: &Path) {}

#[cfg(target_os = "linux")]
fn unmount_import_path(mount_path: &Path) {
    for program in ["fusermount3", "fusermount"] {
        match Command::new(program).arg("-u").arg("-z").arg(mount_path).status() {
            Ok(status) if status.success() => return,
            Ok(status) => {
                tracing::debug!(
                    program,
                    status = ?status.code(),
                    mount_path = %mount_path.display(),
                    "AgentHarborFS import unmount command did not succeed"
                );
            }
            Err(err) => {
                tracing::debug!(
                    program,
                    error = %err,
                    mount_path = %mount_path.display(),
                    "AgentHarborFS import unmount command unavailable"
                );
            }
        }
    }
}

#[cfg(all(target_os = "macos", agentharborfs_fuse))]
fn unmount_import_path(mount_path: &Path) {
    match Command::new("umount").arg(mount_path).status() {
        Ok(status) if status.success() => {}
        Ok(status) => {
            tracing::debug!(
                status = ?status.code(),
                mount_path = %mount_path.display(),
                "AgentHarborFS import umount command did not succeed"
            );
        }
        Err(err) => {
            tracing::debug!(
                error = %err,
                mount_path = %mount_path.display(),
                "AgentHarborFS import umount command unavailable"
            );
        }
    }
}

struct ImportedBranchRuntimeConfig {
    import_id: String,
    branch_id: String,
    source_base_url: Url,
    ahr_offline_source: bool,
    token: Option<String>,
    source_host_id: Option<String>,
    proxy_mode: Option<String>,
    manifest: AgentHarborFsManifestResponse,
    cas: DiskBlobStore,
    /// Which blobs of the shared store the import may read: for a tenant's
    /// import, the ones its own upload carried (none for an import fetched
    /// lazily from its source).
    blob_trust: ImportBlobTrust,
}

impl ImportedBranchRuntime {
    fn new(config: ImportedBranchRuntimeConfig) -> ServerResult<Self> {
        validate_import_manifest_shape(&config.manifest)?;
        let nodes = imported_manifest_tree(&config.manifest)?;
        Ok(Self {
            import_id: config.import_id,
            branch_id: config.branch_id,
            source_base_url: config.source_base_url,
            ahr_offline_source: config.ahr_offline_source,
            token: config.token,
            source_host_id: config.source_host_id,
            proxy_mode: config.proxy_mode,
            manifest: config.manifest,
            cas: config.cas,
            nodes,
            blob_trust: Mutex::new(config.blob_trust),
            blob_locks: Mutex::new(HashMap::new()),
            evidence: Mutex::new(ImportEvidenceState::default()),
        })
    }

    /// Whether this import holds `hash` ([`ImportBlobTrust`]): for a tenant's
    /// import, its upload carried it or it fetched it from its source and
    /// verified it.
    fn possesses(&self, hash: &str) -> ServerResult<bool> {
        let trust = self.blob_trust.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*trust {
            ImportBlobTrust::SharedStore => {
                self.cas.has_blob(hash).map_err(|err| map_cas_read_error(err, hash))
            }
            ImportBlobTrust::Possessed(held) => Ok(held.contains(hash)),
        }
    }

    /// Whether `hash` is a blob of this import's manifest that the import
    /// holds: what the import may hand out as its own (the blob route, a
    /// share of the import).
    fn holds_manifest_blob(&self, hash: &str) -> ServerResult<bool> {
        if !self.file_entries().iter().any(|entry| entry.hash == hash) {
            return Ok(false);
        }
        self.possesses(hash)
    }

    fn record_possession(&self, hash: &str) {
        let mut trust = self.blob_trust.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let ImportBlobTrust::Possessed(held) = &mut *trust {
            held.insert(hash.to_string());
        }
    }

    /// The bytes of the manifest entry with `hash`, read the way
    /// [`Self::fetch_verified_blob`] reads them.
    fn blob_for_hash(&self, hash: &str) -> ServerResult<Vec<u8>> {
        let entry = self
            .file_entries()
            .into_iter()
            .find(|entry| entry.hash == hash)
            .cloned()
            .ok_or_else(|| {
                ServerError::NotFound(format!("AgentHarborFS blob '{hash}' not found"))
            })?;
        self.fetch_verified_blob(&entry)
    }

    fn manifest_blob_hashes(&self) -> Vec<String> {
        self.manifest
            .entries
            .iter()
            .filter(|entry| entry.kind != AgentHarborFsManifestEntryKind::Directory)
            .map(|entry| entry.hash.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn manifest_response(
        &self,
        query: &AgentHarborFsManifestQuery,
    ) -> ServerResult<AgentHarborFsManifestResponse> {
        let prefix = normalize_manifest_prefix(query.prefix.as_deref())?;
        let filtered = self
            .manifest
            .entries
            .iter()
            .filter(|entry| prefix.as_ref().is_none_or(|prefix| entry.path.starts_with(prefix)))
            .cloned()
            .collect::<Vec<_>>();
        let total_entries = filtered.len();
        let cursor = parse_manifest_cursor(query.cursor.as_deref())?;
        if cursor > total_entries {
            return Err(ServerError::BadRequest(format!(
                "manifest cursor '{}' is past the end of the result set",
                query.cursor.as_deref().unwrap_or_default()
            )));
        }
        let limit = query.limit.unwrap_or(total_entries.saturating_sub(cursor));
        if limit == 0 && query.limit.is_some() {
            return Err(ServerError::BadRequest(
                "manifest limit must be greater than zero".to_string(),
            ));
        }
        let end = cursor.saturating_add(limit).min(total_entries);
        Ok(AgentHarborFsManifestResponse {
            version: self.manifest.version,
            source_kind: "branch".to_string(),
            source_id: self.branch_id.clone(),
            snapshot_id: self.manifest.snapshot_id.clone(),
            algorithm: self.manifest.algorithm.clone(),
            manifest_hash: self.manifest.manifest_hash.clone(),
            entries: filtered[cursor..end].to_vec(),
            total_entries,
            next_cursor: (end < total_entries).then(|| end.to_string()),
        })
    }

    fn status_response(&self) -> ServerResult<AgentHarborFsBranchStatusResponse> {
        let file_entries = self.file_entries();
        let files_total = file_entries.len();
        let bytes_total = file_entries.iter().map(|entry| entry.size).sum();
        let mut blobs_fetched = 0usize;
        let mut bytes_fetched = 0u64;
        let mut missing_blobs = Vec::new();
        // What this import holds, never what the shared store holds: the
        // store's presence of another tenant's blob is not this import's.
        for entry in &file_entries {
            if self.possesses(&entry.hash)? {
                blobs_fetched += 1;
                bytes_fetched += entry.size;
            } else {
                missing_blobs.push(entry.hash.clone());
            }
        }
        Ok(AgentHarborFsBranchStatusResponse {
            branch_id: self.branch_id.clone(),
            head_snapshot_id: self.manifest.snapshot_id.clone(),
            source: "import".to_string(),
            writable: false,
            mutation_mode: "read-only-import".to_string(),
            forked_from: None,
            materialization: AgentHarborFsMaterializationStatus {
                state: if blobs_fetched == file_entries.len() {
                    "complete"
                } else {
                    "partial"
                }
                .to_string(),
                files_total,
                files_materialized: blobs_fetched,
                bytes_total,
                bytes_materialized: bytes_fetched,
            },
            fetch: AgentHarborFsFetchStatus {
                state: if blobs_fetched == file_entries.len() {
                    "complete"
                } else {
                    "partial"
                }
                .to_string(),
                blobs_total: file_entries.len(),
                blobs_fetched,
                bytes_total,
                bytes_fetched,
                missing_blobs,
            },
            import: Some(self.evidence_snapshot()),
        })
    }

    fn evidence_snapshot(&self) -> AgentHarborFsImportEvidence {
        let evidence = self.evidence.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        AgentHarborFsImportEvidence {
            import_id: self.import_id.clone(),
            source_base_url: self.source_base_url.to_string(),
            source_branch_id: self.branch_id.clone(),
            manifest_hash: self.manifest.manifest_hash.clone(),
            source_blob_requests: evidence.source_blob_requests,
            local_blob_hits: evidence.local_blob_hits,
            snapshot_index_entries: evidence.snapshot_index_entries,
            snapshot_index_blob_reads: evidence.snapshot_index_blob_reads,
            verified_blobs: evidence.verified_blobs.values().cloned().collect(),
            errors: evidence.errors.clone(),
        }
    }

    fn file_entries(&self) -> Vec<&AgentHarborFsManifestEntry> {
        self.manifest
            .entries
            .iter()
            .filter(|entry| entry.kind != AgentHarborFsManifestEntryKind::Directory)
            .collect()
    }

    // Only consulted by `spawn_import_mount_platform`, which is itself
    // gated to Linux/macOS (FUSE-only fallback path).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn can_materialize_static_tree(&self) -> ServerResult<bool> {
        if !self.ahr_offline_source {
            return Ok(false);
        }
        for entry in self.file_entries() {
            if !self.possesses(&entry.hash)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn prefetch(
        &self,
        request: &AgentHarborFsPrefetchRequest,
    ) -> ServerResult<AgentHarborFsPrefetchResponse> {
        let entries = self.prefetch_entries(request);
        let mut fetched_blobs = 0usize;
        let mut already_local_blobs = 0usize;
        let mut bytes_fetched = 0u64;
        for entry in &entries {
            if self.possesses(&entry.hash)? {
                already_local_blobs += 1;
                continue;
            }
            let bytes = self.fetch_verified_blob(entry)?;
            fetched_blobs += 1;
            bytes_fetched += bytes.len() as u64;
        }
        Ok(AgentHarborFsPrefetchResponse {
            branch_id: self.branch_id.clone(),
            requested_blobs: entries.len(),
            fetched_blobs,
            bytes_fetched,
            already_local_blobs,
        })
    }

    fn prefetch_entries(
        &self,
        request: &AgentHarborFsPrefetchRequest,
    ) -> Vec<AgentHarborFsManifestEntry> {
        let mut selected = BTreeMap::<String, AgentHarborFsManifestEntry>::new();
        let filters_present = request.prefixes.as_ref().is_some_and(|items| !items.is_empty())
            || request.globs.as_ref().is_some_and(|items| !items.is_empty());

        for entry in self
            .manifest
            .entries
            .iter()
            .filter(|entry| entry.kind == AgentHarborFsManifestEntryKind::File)
        {
            if filters_present && !entry_matches_prefetch_filters(entry, request) {
                continue;
            }
            if !is_default_prefetch_excluded(&entry.path) {
                selected.insert(entry.path.clone(), entry.clone());
            }
        }

        let mut recent = self
            .manifest
            .entries
            .iter()
            .filter(|entry| entry.kind == AgentHarborFsManifestEntryKind::File)
            .filter(|entry| !filters_present || entry_matches_prefetch_filters(entry, request))
            .cloned()
            .collect::<Vec<_>>();
        recent.sort_by(|left, right| {
            right
                .mtime_nanos
                .cmp(&left.mtime_nanos)
                .then_with(|| left.path.cmp(&right.path))
        });
        for entry in recent.into_iter().take(200) {
            selected.insert(entry.path.clone(), entry);
        }

        let limit = request.limit.unwrap_or(usize::MAX);
        selected.into_values().take(limit).collect()
    }

    /// The verified bytes of a manifest entry, for this import.
    ///
    /// A blob is read from the shared store only when this import possesses
    /// it ([`Self::possesses`]). Otherwise it is fetched from the import's
    /// source and verified, even when the store already holds those bytes
    /// because another tenant stored them: a manifest hash the importer never
    /// carried must not become the importer's
    /// (`specs/Hosted-Tenant-Isolation.md` design rule 12).
    /// An offline AHR import has no source to fetch from, so an uncarried blob
    /// is refused.
    fn fetch_verified_blob(&self, entry: &AgentHarborFsManifestEntry) -> ServerResult<Vec<u8>> {
        if self.possesses(&entry.hash)? {
            self.record_local_hit();
            return self
                .cas
                .read_blob(&entry.hash)
                .map_err(|err| map_cas_read_error(err, &entry.hash));
        }

        let lock = {
            let mut locks = self.blob_locks.lock().map_err(|_| {
                ServerError::Internal("AgentHarborFS import blob lock poisoned".to_string())
            })?;
            locks
                .entry(entry.hash.clone())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().map_err(|_| {
            ServerError::Internal(
                "AgentHarborFS import blob single-flight lock poisoned".to_string(),
            )
        })?;
        if self.possesses(&entry.hash)? {
            self.record_local_hit();
            return self
                .cas
                .read_blob(&entry.hash)
                .map_err(|err| map_cas_read_error(err, &entry.hash));
        }

        self.record_source_request();
        if self.ahr_offline_source {
            let message = format!(
                "AgentHarborFS blob '{}' for '{}' was not carried in the AHR slim payload; source host is unreachable/offline and lazy fetch is required",
                entry.hash, entry.path
            );
            self.record_error(
                "fetch-needed-offline",
                Some(entry.path.clone()),
                Some(entry.hash.clone()),
                None,
                message.clone(),
            );
            return Err(ServerError::Internal(message));
        }
        let url = self
            .source_base_url
            .join(&format!("/api/v1/agentharborfs/blobs/b3/{}", entry.hash))
            .map_err(|err| {
                ServerError::Internal(format!("invalid AgentHarborFS source blob URL: {err}"))
            })?;
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|err| {
                ServerError::Internal(format!("failed to create AgentHarborFS blob client: {err}"))
            })?;
        let request = import_fetch_request(
            client.get(url),
            self.token.as_deref(),
            self.source_host_id.as_deref(),
            self.proxy_mode.as_deref(),
        );
        let response = request.send().map_err(|err| {
            ServerError::Internal(format!(
                "failed to fetch AgentHarborFS blob '{}': {err:?}",
                entry.hash
            ))
        })?;
        if !response.status().is_success() {
            let message = format!(
                "AgentHarborFS source blob '{}' fetch failed with status {}",
                entry.hash,
                response.status()
            );
            self.record_error(
                "fetch",
                Some(entry.path.clone()),
                Some(entry.hash.clone()),
                None,
                message.clone(),
            );
            return Err(ServerError::Internal(message));
        }
        let bytes = response
            .bytes()
            .map_err(|err| {
                ServerError::Internal(format!(
                    "failed to read AgentHarborFS blob '{}': {err}",
                    entry.hash
                ))
            })?
            .to_vec();
        let actual = blake3::hash(&bytes).to_hex().to_string();
        if actual != entry.hash {
            let message = format!(
                "AgentHarborFS imported blob '{}' failed verification: computed {}",
                entry.hash, actual
            );
            self.record_error(
                "hash-mismatch",
                Some(entry.path.clone()),
                Some(entry.hash.clone()),
                Some(actual),
                message.clone(),
            );
            return Err(ServerError::Internal(message));
        }
        self.cas
            .write_blob(
                &bytes,
                BlobOrigin::Imported {
                    imported_at: SystemTime::now(),
                },
            )
            .map_err(|err| {
                ServerError::Internal(format!(
                    "failed to store imported AgentHarborFS blob: {err}"
                ))
            })?;
        self.cas.pin_blob(&entry.hash, &self.import_id).map_err(|err| {
            ServerError::Internal(format!("failed to pin imported AgentHarborFS blob: {err}"))
        })?;
        self.record_possession(&entry.hash);
        self.record_verified(entry.hash.clone(), bytes.len() as u64);
        Ok(bytes)
    }

    fn record_source_request(&self) {
        let mut evidence = self.evidence.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        evidence.source_blob_requests = evidence.source_blob_requests.saturating_add(1);
    }

    fn record_local_hit(&self) {
        let mut evidence = self.evidence.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        evidence.local_blob_hits = evidence.local_blob_hits.saturating_add(1);
    }

    fn set_snapshot_index_evidence(&self, index_entries: usize, indexed_blob_reads: u64) {
        let mut evidence = self.evidence.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        evidence.snapshot_index_entries = index_entries;
        evidence.snapshot_index_blob_reads = indexed_blob_reads;
    }

    fn record_verified(&self, hash: String, size: u64) {
        let mut evidence = self.evidence.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        evidence
            .verified_blobs
            .entry(hash.clone())
            .or_insert(AgentHarborFsVerifiedBlobEvidence { hash, size });
    }

    fn record_error(
        &self,
        kind: &str,
        path: Option<String>,
        expected_hash: Option<String>,
        actual_hash: Option<String>,
        message: String,
    ) {
        let mut evidence = self.evidence.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        evidence.errors.push(AgentHarborFsImportErrorEvidence {
            kind: kind.to_string(),
            path,
            expected_hash,
            actual_hash,
            message,
        });
    }
}

fn imported_manifest_tree(
    manifest: &AgentHarborFsManifestResponse,
) -> ServerResult<BTreeMap<u64, ImportedNode>> {
    let mut nodes = BTreeMap::new();
    let mut path_to_ino = HashMap::new();
    nodes.insert(
        1,
        ImportedNode {
            ino: 1,
            parent: 1,
            entry: None,
            children: BTreeMap::new(),
        },
    );
    path_to_ino.insert(String::new(), 1);
    let mut next_ino = 2u64;

    let mut entries = manifest.entries.clone();
    entries.sort_by_key(|entry| (entry.path.matches('/').count(), entry.path.clone()));
    for entry in entries {
        let path = normalize_manifest_entry_path(&entry.path)?;
        ensure_import_parent_dirs(&mut nodes, &mut path_to_ino, &mut next_ino, &path)?;
        if path_to_ino.contains_key(&path) {
            if let Some(ino) = path_to_ino.get(&path).copied() {
                if let Some(node) = nodes.get_mut(&ino) {
                    node.entry = Some(entry);
                }
            }
            continue;
        }
        let (parent_path, name) = split_import_path(&path);
        let parent = *path_to_ino.get(&parent_path).ok_or_else(|| {
            ServerError::Internal(format!(
                "AgentHarborFS import parent '{}' missing",
                parent_path
            ))
        })?;
        let ino = next_ino;
        next_ino += 1;
        nodes.insert(
            ino,
            ImportedNode {
                ino,
                parent,
                entry: Some(entry),
                children: BTreeMap::new(),
            },
        );
        nodes.get_mut(&parent).expect("parent inserted").children.insert(name, ino);
        path_to_ino.insert(path, ino);
    }
    Ok(nodes)
}

fn ensure_import_parent_dirs(
    nodes: &mut BTreeMap<u64, ImportedNode>,
    path_to_ino: &mut HashMap<String, u64>,
    next_ino: &mut u64,
    path: &str,
) -> ServerResult<()> {
    let mut current = String::new();
    for component in path
        .split('/')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .skip(1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let child_path = if current.is_empty() {
            component.to_string()
        } else {
            format!("{current}/{component}")
        };
        if !path_to_ino.contains_key(&child_path) {
            let parent = *path_to_ino.get(&current).ok_or_else(|| {
                ServerError::Internal(format!("AgentHarborFS import parent '{}' missing", current))
            })?;
            let ino = *next_ino;
            *next_ino += 1;
            nodes.insert(
                ino,
                ImportedNode {
                    ino,
                    parent,
                    entry: Some(AgentHarborFsManifestEntry {
                        path: child_path.clone(),
                        kind: AgentHarborFsManifestEntryKind::Directory,
                        hash: blake3::hash(child_path.as_bytes()).to_hex().to_string(),
                        size: 0,
                        mode: 0o755,
                        uid: None,
                        gid: None,
                        mtime_nanos: None,
                    }),
                    children: BTreeMap::new(),
                },
            );
            nodes
                .get_mut(&parent)
                .expect("parent inserted")
                .children
                .insert(component.to_string(), ino);
            path_to_ino.insert(child_path.clone(), ino);
        }
        current = child_path;
    }
    Ok(())
}

/// Refuse an import manifest whose tree cannot be materialized without
/// writing through a link.
///
/// A manifest is the importer's claim. One that names `a` as a symlink to a
/// directory outside the import and then `a/x` as a file would, on a server
/// without FUSE, write `a/x` through the link
/// (`materialize_static_import_tree`), outside the import's mount. So every
/// path names exactly one entry, and every entry's ancestors are directories:
/// never a file or a symlink entry.
fn validate_import_manifest_shape(manifest: &AgentHarborFsManifestResponse) -> ServerResult<()> {
    let mut kinds = HashMap::<&str, &AgentHarborFsManifestEntryKind>::new();
    for entry in &manifest.entries {
        normalize_manifest_entry_path(&entry.path)?;
        if kinds.insert(entry.path.as_str(), &entry.kind).is_some() {
            return Err(ServerError::BadRequest(format!(
                "AgentHarborFS import manifest names '{}' more than once",
                entry.path
            )));
        }
    }
    for entry in &manifest.entries {
        let mut ancestor = entry.path.as_str();
        while let Some((parent, _)) = ancestor.rsplit_once('/') {
            let kind = match kinds.get(parent) {
                Some(AgentHarborFsManifestEntryKind::Symlink) => Some("symlink"),
                Some(AgentHarborFsManifestEntryKind::File) => Some("file"),
                Some(AgentHarborFsManifestEntryKind::Directory) | None => None,
            };
            if let Some(kind) = kind {
                return Err(ServerError::BadRequest(format!(
                    "AgentHarborFS import manifest entry '{}' lies under the {kind} entry '{parent}'",
                    entry.path
                )));
            }
            ancestor = parent;
        }
    }
    Ok(())
}

fn normalize_manifest_entry_path(path: &str) -> ServerResult<String> {
    if path.is_empty()
        || path.starts_with('/')
        || path.split('/').any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(ServerError::BadRequest(format!(
            "invalid AgentHarborFS manifest path '{}'",
            path
        )));
    }
    Ok(path.to_string())
}

fn split_import_path(path: &str) -> (String, String) {
    match path.rsplit_once('/') {
        Some((parent, name)) => (parent.to_string(), name.to_string()),
        None => (String::new(), path.to_string()),
    }
}

fn is_default_prefetch_excluded(path: &str) -> bool {
    path.split('/').any(|part| {
        matches!(
            part,
            ".git" | "node_modules" | "target" | "dist" | "build" | ".next" | ".cache"
        )
    })
}

fn entry_matches_prefetch_filters(
    entry: &AgentHarborFsManifestEntry,
    request: &AgentHarborFsPrefetchRequest,
) -> bool {
    let prefix_match = request.prefixes.as_ref().is_none_or(|prefixes| {
        prefixes.is_empty() || prefixes.iter().any(|prefix| entry.path.starts_with(prefix))
    });
    let glob_match = request.globs.as_ref().is_none_or(|globs| {
        globs.is_empty() || globs.iter().any(|glob| simple_glob_match(glob, &entry.path))
    });
    prefix_match && glob_match
}

fn simple_glob_match(pattern: &str, value: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let Some((head, tail)) = pattern.split_once('*') else {
        return pattern == value;
    };
    value.starts_with(head) && value.ends_with(tail)
}

#[cfg(agentharborfs_fuse)]
struct ImportedBranchFs {
    runtime: Arc<ImportedBranchRuntime>,
}

#[cfg(agentharborfs_fuse)]
impl ImportedBranchFs {
    const TTL: Duration = Duration::from_secs(1);

    fn attr_for_node(&self, node: &ImportedNode) -> fuser::FileAttr {
        let entry = node.entry.as_ref();
        let kind = match entry.map(|entry| &entry.kind) {
            Some(AgentHarborFsManifestEntryKind::Directory) | None => fuser::FileType::Directory,
            Some(AgentHarborFsManifestEntryKind::Symlink) => fuser::FileType::Symlink,
            Some(AgentHarborFsManifestEntryKind::File) => fuser::FileType::RegularFile,
        };
        let size = entry.map_or(0, |entry| entry.size);
        let perm = entry.map_or(0o755, |entry| (entry.mode & 0o7777) as u16);
        let mtime = entry
            .and_then(|entry| entry.mtime_nanos)
            .and_then(system_time_from_nanos)
            .unwrap_or(SystemTime::UNIX_EPOCH);
        fuser::FileAttr {
            ino: node.ino,
            size,
            blocks: size.div_ceil(512),
            atime: mtime,
            mtime,
            ctime: mtime,
            crtime: mtime,
            kind,
            perm,
            nlink: if kind == fuser::FileType::Directory {
                2
            } else {
                1
            },
            uid: entry.and_then(|entry| entry.uid).unwrap_or(0),
            gid: entry.and_then(|entry| entry.gid).unwrap_or(0),
            rdev: 0,
            blksize: 512,
            flags: 0,
        }
    }
}

#[cfg(agentharborfs_fuse)]
impl fuser::Filesystem for ImportedBranchFs {
    fn lookup(
        &mut self,
        _req: &fuser::Request<'_>,
        parent: u64,
        name: &std::ffi::OsStr,
        reply: fuser::ReplyEntry,
    ) {
        let Some(parent_node) = self.runtime.nodes.get(&parent) else {
            reply.error(libc::ENOENT);
            return;
        };
        let name = name.to_string_lossy();
        let Some(ino) = parent_node.children.get(name.as_ref()).copied() else {
            reply.error(libc::ENOENT);
            return;
        };
        let Some(node) = self.runtime.nodes.get(&ino) else {
            reply.error(libc::ENOENT);
            return;
        };
        reply.entry(&Self::TTL, &self.attr_for_node(node), 0);
    }

    fn getattr(
        &mut self,
        _req: &fuser::Request<'_>,
        ino: u64,
        _fh: Option<u64>,
        reply: fuser::ReplyAttr,
    ) {
        let Some(node) = self.runtime.nodes.get(&ino) else {
            reply.error(libc::ENOENT);
            return;
        };
        reply.attr(&Self::TTL, &self.attr_for_node(node));
    }

    fn open(&mut self, _req: &fuser::Request<'_>, ino: u64, flags: i32, reply: fuser::ReplyOpen) {
        let Some(node) = self.runtime.nodes.get(&ino) else {
            reply.error(libc::ENOENT);
            return;
        };
        if !matches!(
            node.entry.as_ref().map(|entry| &entry.kind),
            Some(AgentHarborFsManifestEntryKind::File)
        ) {
            reply.error(libc::EISDIR);
            return;
        }
        if flags & libc::O_ACCMODE != libc::O_RDONLY {
            reply.error(libc::EROFS);
            return;
        }
        reply.opened(0, 0);
    }

    fn read(
        &mut self,
        _req: &fuser::Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: fuser::ReplyData,
    ) {
        let Some(node) = self.runtime.nodes.get(&ino) else {
            reply.error(libc::ENOENT);
            return;
        };
        let Some(entry) = node.entry.as_ref() else {
            reply.error(libc::EISDIR);
            return;
        };
        if entry.kind != AgentHarborFsManifestEntryKind::File {
            reply.error(libc::EISDIR);
            return;
        }
        match self.runtime.fetch_verified_blob(entry) {
            Ok(bytes) => {
                let start = offset.max(0) as usize;
                if start >= bytes.len() {
                    reply.data(&[]);
                    return;
                }
                let end = start.saturating_add(size as usize).min(bytes.len());
                reply.data(&bytes[start..end]);
            }
            Err(err) => {
                tracing::warn!(error = %err, path = %entry.path, "AgentHarborFS imported blob read failed");
                reply.error(libc::EIO);
            }
        }
    }

    fn readlink(&mut self, _req: &fuser::Request<'_>, ino: u64, reply: fuser::ReplyData) {
        let Some(node) = self.runtime.nodes.get(&ino) else {
            reply.error(libc::ENOENT);
            return;
        };
        let Some(entry) = node.entry.as_ref() else {
            reply.error(libc::EINVAL);
            return;
        };
        if entry.kind != AgentHarborFsManifestEntryKind::Symlink {
            reply.error(libc::EINVAL);
            return;
        }
        match self.runtime.fetch_verified_blob(entry) {
            Ok(bytes) => reply.data(&bytes),
            Err(err) => {
                tracing::warn!(error = %err, path = %entry.path, "AgentHarborFS imported symlink read failed");
                reply.error(libc::EIO);
            }
        }
    }

    fn readdir(
        &mut self,
        _req: &fuser::Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        mut reply: fuser::ReplyDirectory,
    ) {
        let Some(node) = self.runtime.nodes.get(&ino) else {
            reply.error(libc::ENOENT);
            return;
        };
        if !matches!(
            node.entry.as_ref().map(|entry| &entry.kind),
            Some(AgentHarborFsManifestEntryKind::Directory) | None
        ) {
            reply.error(libc::ENOTDIR);
            return;
        }
        let mut entries = Vec::new();
        entries.push((node.ino, fuser::FileType::Directory, ".".to_string()));
        entries.push((node.parent, fuser::FileType::Directory, "..".to_string()));
        for (name, child_ino) in &node.children {
            if let Some(child) = self.runtime.nodes.get(child_ino) {
                entries.push((*child_ino, self.attr_for_node(child).kind, name.clone()));
            }
        }
        for (index, (child_ino, kind, name)) in
            entries.into_iter().enumerate().skip(offset.max(0) as usize)
        {
            if reply.add(child_ino, (index + 1) as i64, kind, name) {
                break;
            }
        }
        reply.ok();
    }
}

// Used only by the FUSE ImportedBranchFs::attr_for_node; dead when FUSE is off.
#[cfg_attr(not(agentharborfs_fuse), allow(dead_code))]
fn system_time_from_nanos(nanos: i128) -> Option<SystemTime> {
    if nanos < 0 {
        return None;
    }
    let secs = (nanos / 1_000_000_000) as u64;
    let sub = (nanos % 1_000_000_000) as u32;
    Some(SystemTime::UNIX_EPOCH + Duration::new(secs, sub))
}

/// Render a failed `git` invocation into a diagnosable error string.
///
/// `stderr` alone is not enough: when the child never reaches `main` — a
/// Windows loader failure such as `STATUS_DLL_INIT_FAILED` (0xC0000142), or a
/// signal on Unix — it exits non-zero with *empty* stderr, and the old message
/// ("git diff failed: ") named a real failure while identifying nothing. Always
/// include the exit status so the code is recoverable from logs.
fn git_command_failure(label: &str, output: &std::process::Output) -> ServerError {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    let status = match output.status.code() {
        // Also render hex: Windows loader/exception codes (0xC0000142,
        // 0xC0000005, ...) are unreadable in decimal.
        Some(code) => format!("exit code {code} ({code:#010x})"),
        None => format!("terminated by signal ({})", output.status),
    };
    if stderr.is_empty() {
        ServerError::Internal(format!(
            "{label} failed: {status}; no stderr (the process likely never started)"
        ))
    } else {
        ServerError::Internal(format!("{label} failed: {status}: {stderr}"))
    }
}

fn git_diff(from_dir: &Path, to_dir: &Path, stat: bool) -> ServerResult<String> {
    let (working_dir, from_name, to_name) = no_index_paths(from_dir, to_dir)?;
    let mut command = Command::new("git");
    command.current_dir(working_dir);
    command.arg("diff").arg("--no-index");
    command.arg("--find-renames");
    if stat {
        command.arg("--stat");
    }
    command.arg(from_name).arg(to_name);

    let output = command
        .reliable_output()
        .map_err(|err| ServerError::Internal(format!("failed to execute git diff: {}", err)))?;

    if output.status.success() || output.status.code() == Some(1) {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(git_command_failure("git diff", &output))
    }
}

fn git_file_stats(from_dir: &Path, to_dir: &Path) -> ServerResult<Vec<SnapshotDiffFileStat>> {
    let mut statuses = git_name_status(from_dir, to_dir)?;
    let mut stats = git_numstat(from_dir, to_dir)?;

    let mut files = Vec::new();
    for (index, mut stat) in stats.drain(..).enumerate() {
        if let Some(status) = statuses.get(index) {
            stat.status = status.status.clone();
            stat.path = status.path.clone();
            stat.old_path = status.old_path.clone().or(stat.old_path);
        }
        files.push(stat);
    }

    if statuses.len() > files.len() {
        for status in statuses.drain(files.len()..) {
            files.push(SnapshotDiffFileStat {
                path: status.path,
                old_path: status.old_path,
                status: status.status,
                lines_added: 0,
                lines_removed: 0,
                binary: false,
            });
        }
    }

    files.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.old_path.cmp(&right.old_path))
            .then_with(|| left.status.cmp(&right.status))
    });
    Ok(files)
}

#[derive(Debug, Clone)]
struct NameStatusEntry {
    status: String,
    path: String,
    old_path: Option<String>,
}

fn git_name_status(from_dir: &Path, to_dir: &Path) -> ServerResult<Vec<NameStatusEntry>> {
    let (working_dir, from_name, to_name) = no_index_paths(from_dir, to_dir)?;
    let output = Command::new("git")
        .current_dir(working_dir)
        .arg("diff")
        .arg("--no-index")
        .arg("--find-renames")
        .arg("--name-status")
        .arg("-z")
        .arg(from_name)
        .arg(to_name)
        .reliable_output()
        .map_err(|err| ServerError::Internal(format!("failed to execute git diff: {}", err)))?;

    if !(output.status.success() || output.status.code() == Some(1)) {
        return Err(git_command_failure("git diff --name-status", &output));
    }

    parse_name_status_z(&output.stdout)
}

fn git_numstat(from_dir: &Path, to_dir: &Path) -> ServerResult<Vec<SnapshotDiffFileStat>> {
    let (working_dir, from_name, to_name) = no_index_paths(from_dir, to_dir)?;
    let output = Command::new("git")
        .current_dir(working_dir)
        .arg("diff")
        .arg("--no-index")
        .arg("--find-renames")
        .arg("--numstat")
        .arg("-z")
        .arg(from_name)
        .arg(to_name)
        .reliable_output()
        .map_err(|err| ServerError::Internal(format!("failed to execute git diff: {}", err)))?;

    if !(output.status.success() || output.status.code() == Some(1)) {
        return Err(git_command_failure("git diff --numstat", &output));
    }

    parse_numstat_z(&output.stdout)
}

fn parse_name_status_z(bytes: &[u8]) -> ServerResult<Vec<NameStatusEntry>> {
    let fields = String::from_utf8_lossy(bytes)
        .split('\0')
        .filter(|field| !field.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut entries = Vec::new();
    let mut index = 0usize;

    while index < fields.len() {
        let raw_status = fields[index].clone();
        index += 1;
        let code = raw_status.chars().next().unwrap_or('M');
        match code {
            'R' => {
                let old_path = fields.get(index).ok_or_else(|| {
                    ServerError::Internal("git diff rename status missing old path".to_string())
                })?;
                let new_path = fields.get(index + 1).ok_or_else(|| {
                    ServerError::Internal("git diff rename status missing new path".to_string())
                })?;
                index += 2;
                entries.push(NameStatusEntry {
                    status: "renamed".to_string(),
                    path: normalize_no_index_path(new_path),
                    old_path: Some(normalize_no_index_path(old_path)),
                });
            }
            _ => {
                let raw_path = fields.get(index).ok_or_else(|| {
                    ServerError::Internal("git diff name status missing path".to_string())
                })?;
                index += 1;
                entries.push(NameStatusEntry {
                    status: diff_status_label(code).to_string(),
                    path: normalize_no_index_path(raw_path),
                    old_path: None,
                });
            }
        }
    }

    Ok(entries)
}

fn parse_numstat_z(bytes: &[u8]) -> ServerResult<Vec<SnapshotDiffFileStat>> {
    let fields = String::from_utf8_lossy(bytes)
        .split('\0')
        .filter(|field| !field.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut entries = Vec::new();
    let mut index = 0usize;

    while index < fields.len() {
        let counts = fields
            .get(index)
            .ok_or_else(|| ServerError::Internal("git diff numstat missing counts".to_string()))?;
        let from_path = fields.get(index + 1).ok_or_else(|| {
            ServerError::Internal("git diff numstat missing source path".to_string())
        })?;
        let to_path = fields.get(index + 2).ok_or_else(|| {
            ServerError::Internal("git diff numstat missing target path".to_string())
        })?;
        index += 3;

        let mut parts = counts.split('\t');
        let added = parts.next().unwrap_or_default();
        let removed = parts.next().unwrap_or_default();
        let binary = added == "-" || removed == "-";
        let normalized_from = normalize_no_index_optional_path(from_path);
        let normalized_to = normalize_no_index_optional_path(to_path);
        let path = normalized_to.clone().or_else(|| normalized_from.clone()).ok_or_else(|| {
            ServerError::Internal("git diff numstat has no file path".to_string())
        })?;
        let old_path = match (normalized_from, normalized_to) {
            (Some(from), Some(to)) if from != to => Some(from),
            _ => None,
        };

        entries.push(SnapshotDiffFileStat {
            path,
            old_path,
            status: "modified".to_string(),
            lines_added: added.parse::<usize>().unwrap_or(0),
            lines_removed: removed.parse::<usize>().unwrap_or(0),
            binary,
        });
    }

    Ok(entries)
}

fn diff_status_label(code: char) -> &'static str {
    match code {
        'A' => "added",
        'D' => "deleted",
        'T' => "typeChanged",
        _ => "modified",
    }
}

fn normalize_no_index_diff(diff: &str) -> String {
    let mut in_hunk = false;
    let mut normalized = diff
        .lines()
        .map(|line| normalize_no_index_diff_line(line, &mut in_hunk))
        .collect::<Vec<_>>()
        .join("\n");
    if diff.ends_with('\n') {
        normalized.push('\n');
    }
    normalized
}

fn normalize_no_index_diff_line(line: &str, in_hunk: &mut bool) -> String {
    if let Some(rest) = line.strip_prefix("diff --git ") {
        *in_hunk = false;
        let parts = rest.split_whitespace().map(normalize_no_index_path).collect::<Vec<_>>();
        return format!("diff --git {}", parts.join(" "));
    }

    if line.starts_with("@@ ") {
        *in_hunk = true;
        return line.to_string();
    }

    if !*in_hunk {
        if let Some(binary_line) = normalize_binary_diff_line(line) {
            return binary_line;
        }

        for marker in ["--- ", "+++ "] {
            if let Some(path) = line.strip_prefix(marker) {
                return format!("{marker}{}", normalize_no_index_path(path));
            }
        }

        for marker in ["rename from ", "rename to "] {
            if let Some(path) = line.strip_prefix(marker) {
                return format!("{marker}{}", normalize_no_index_path(path));
            }
        }

        if let Some((path, rest)) = line.split_once('|') {
            let trimmed = path.trim_start();
            let leading = &path[..path.len() - trimmed.len()];
            return format!("{leading}{}|{rest}", normalize_no_index_stat_path(trimmed));
        }
    }

    line.to_string()
}

fn normalize_no_index_path(path: &str) -> String {
    path.strip_prefix("a/from/")
        .map(|rest| format!("a/{rest}"))
        .or_else(|| path.strip_prefix("a/to/").map(|rest| format!("a/{rest}")))
        .or_else(|| path.strip_prefix("b/to/").map(|rest| format!("b/{rest}")))
        .or_else(|| path.strip_prefix("b/from/").map(|rest| format!("b/{rest}")))
        .or_else(|| path.strip_prefix("from/").map(str::to_string))
        .or_else(|| path.strip_prefix("to/").map(str::to_string))
        .unwrap_or_else(|| path.to_string())
}

fn normalize_no_index_optional_path(path: &str) -> Option<String> {
    if path == "/dev/null" {
        return None;
    }

    Some(normalize_no_index_path(path))
}

fn normalize_binary_diff_line(line: &str) -> Option<String> {
    let rest = line.strip_prefix("Binary files ")?;
    let (left, right) = rest.split_once(" and ")?;
    let right = right.strip_suffix(" differ")?;
    Some(format!(
        "Binary files {} and {} differ",
        normalize_no_index_optional_path(left).unwrap_or_else(|| "/dev/null".to_string()),
        normalize_no_index_optional_path(right).unwrap_or_else(|| "/dev/null".to_string())
    ))
}

fn normalize_no_index_stat_path(path: &str) -> String {
    path.replace("a/from/", "a/")
        .replace("a/to/", "a/")
        .replace("b/from/", "b/")
        .replace("b/to/", "b/")
        .replace("from/", "")
        .replace("to/", "")
}

fn no_index_paths<'a>(
    from_dir: &'a Path,
    to_dir: &'a Path,
) -> ServerResult<(&'a Path, &'a str, &'a str)> {
    let working_dir = from_dir.parent().ok_or_else(|| {
        ServerError::Internal("snapshot diff source directory has no parent".to_string())
    })?;
    let to_parent = to_dir.parent().ok_or_else(|| {
        ServerError::Internal("snapshot diff target directory has no parent".to_string())
    })?;
    if working_dir != to_parent {
        return Err(ServerError::Internal(
            "snapshot diff directories must share a parent".to_string(),
        ));
    }

    let from_name = from_dir.file_name().and_then(|name| name.to_str()).ok_or_else(|| {
        ServerError::Internal("snapshot diff source directory is not valid UTF-8".to_string())
    })?;
    let to_name = to_dir.file_name().and_then(|name| name.to_str()).ok_or_else(|| {
        ServerError::Internal("snapshot diff target directory is not valid UTF-8".to_string())
    })?;

    Ok((working_dir, from_name, to_name))
}

fn rehash_persisted_snapshot_content(
    path: &Path,
    local_id: &str,
) -> ServerResult<PersistedSnapshotHash> {
    ensure_snapshot_content_exists(path, local_id)?;
    let (digest, size_bytes) = hash_persisted_snapshot_node(path)?;
    let root_hash = data_encoding::BASE32_NOPAD.encode(digest.as_bytes()).to_ascii_lowercase();
    let identifier = AgentHarborFsSnapshotIdentifier::blake3(root_hash.clone(), size_bytes)
        .map_err(|err| ServerError::Internal(format!("invalid persisted snapshot hash: {err}")))?;

    Ok(PersistedSnapshotHash {
        algorithm: identifier.algorithm.clone(),
        content_id: identifier.to_string(),
        root_hash,
        size_bytes,
    })
}

fn hash_persisted_snapshot_node(path: &Path) -> ServerResult<(blake3::Hash, u64)> {
    let metadata = fs::symlink_metadata(path).map_err(|err| {
        ServerError::Internal(format!(
            "failed to inspect persisted snapshot content '{}': {err}",
            path.display()
        ))
    })?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"agent-harbor-rest-persisted-snapshot-node-v1");

    if metadata.file_type().is_symlink() {
        hasher.update(b"symlink");
        hash_persisted_metadata(&mut hasher, &metadata);
        let target = fs::read_link(path).map_err(|err| {
            ServerError::Internal(format!(
                "failed to read persisted snapshot symlink '{}': {err}",
                path.display()
            ))
        })?;
        hash_string(&mut hasher, &target.to_string_lossy());
        return Ok((hasher.finalize(), target.to_string_lossy().len() as u64));
    }

    if metadata.is_file() {
        hasher.update(b"file");
        hash_persisted_metadata(&mut hasher, &metadata);
        hash_len(&mut hasher, metadata.len());
        let content_digest = hash_file_content(path)?;
        hasher.update(content_digest.as_bytes());
        return Ok((hasher.finalize(), metadata.len()));
    }

    if metadata.is_dir() {
        hasher.update(b"dir");
        hash_persisted_metadata(&mut hasher, &metadata);
        let mut entries = fs::read_dir(path)
            .map_err(|err| {
                ServerError::Internal(format!(
                    "failed to read persisted snapshot directory '{}': {err}",
                    path.display()
                ))
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| {
                ServerError::Internal(format!(
                    "failed to read persisted snapshot directory entry '{}': {err}",
                    path.display()
                ))
            })?;
        entries.sort_by_key(|entry| entry.file_name());
        hash_len(&mut hasher, entries.len() as u64);

        let mut size_bytes = 0u64;
        for entry in entries {
            let name = entry.file_name().into_string().map_err(|_| {
                ServerError::Internal(format!(
                    "persisted snapshot path '{}' is not valid UTF-8",
                    entry.path().display()
                ))
            })?;
            hash_string(&mut hasher, &name);
            let (child_digest, child_size) = hash_persisted_snapshot_node(&entry.path())?;
            hasher.update(child_digest.as_bytes());
            size_bytes = size_bytes.saturating_add(child_size);
        }

        return Ok((hasher.finalize(), size_bytes));
    }

    Err(ServerError::Internal(format!(
        "persisted snapshot content '{}' has unsupported file type",
        path.display()
    )))
}

fn hash_file_content(path: &Path) -> ServerResult<blake3::Hash> {
    let mut file = fs::File::open(path).map_err(|err| {
        ServerError::Internal(format!(
            "failed to open persisted snapshot file '{}': {err}",
            path.display()
        ))
    })?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0u8; 8192];
    loop {
        let bytes_read = file.read(&mut buffer).map_err(|err| {
            ServerError::Internal(format!(
                "failed to read persisted snapshot file '{}': {err}",
                path.display()
            ))
        })?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
    }
    Ok(hasher.finalize())
}

fn hash_persisted_metadata(hasher: &mut blake3::Hasher, metadata: &fs::Metadata) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hasher.update(&metadata.mode().to_le_bytes());
        hasher.update(&metadata.uid().to_le_bytes());
        hasher.update(&metadata.gid().to_le_bytes());
        hasher.update(&metadata.mtime().to_le_bytes());
        hasher.update(&metadata.mtime_nsec().to_le_bytes());
    }

    #[cfg(not(unix))]
    {
        hasher.update(&u32::from(metadata.permissions().readonly()).to_le_bytes());
        hasher.update(&metadata.len().to_le_bytes());
    }
}

fn hash_string(hasher: &mut blake3::Hasher, value: &str) {
    hash_len(hasher, value.len() as u64);
    hasher.update(value.as_bytes());
}

fn hash_len(hasher: &mut blake3::Hasher, value: u64) {
    hasher.update(&value.to_le_bytes());
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CanonicalAgentHarborFsManifest<'a> {
    version: u32,
    snapshot_id: &'a str,
    algorithm: &'a str,
    entries: &'a [AgentHarborFsManifestEntry],
}

fn canonical_manifest_hash(
    snapshot_id: &str,
    entries: &[AgentHarborFsManifestEntry],
) -> ServerResult<String> {
    let bytes = serde_json::to_vec(&CanonicalAgentHarborFsManifest {
        version: 1,
        snapshot_id,
        algorithm: "b3",
        entries,
    })
    .map_err(|err| {
        ServerError::Internal(format!("failed to encode AgentHarborFS manifest: {err}"))
    })?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

fn collect_manifest_entries(
    cas: &DiskBlobStore,
    root: &Path,
) -> ServerResult<Vec<AgentHarborFsManifestEntry>> {
    let mut entries = Vec::new();
    collect_manifest_entries_inner(cas, root, root, &mut entries)?;
    entries
        .sort_by(|left, right| left.path.cmp(&right.path).then_with(|| left.kind.cmp(&right.kind)));
    Ok(entries)
}

fn collect_manifest_entries_inner(
    cas: &DiskBlobStore,
    root: &Path,
    current: &Path,
    entries: &mut Vec<AgentHarborFsManifestEntry>,
) -> ServerResult<()> {
    let mut children = fs::read_dir(current)
        .map_err(|err| {
            ServerError::Internal(format!(
                "failed to read snapshot manifest directory '{}': {err}",
                current.display()
            ))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| {
            ServerError::Internal(format!(
                "failed to read snapshot manifest directory entry '{}': {err}",
                current.display()
            ))
        })?;
    children.sort_by_key(|entry| entry.file_name());

    for child in children {
        let path = child.path();
        let relative = path.strip_prefix(root).map_err(|err| {
            ServerError::Internal(format!(
                "failed to relativize manifest path '{}': {err}",
                path.display()
            ))
        })?;
        let manifest_path = relative.to_string_lossy().replace('\\', "/");
        let metadata = fs::symlink_metadata(&path).map_err(|err| {
            ServerError::Internal(format!(
                "failed to inspect snapshot manifest path '{}': {err}",
                path.display()
            ))
        })?;
        let (kind, hash, size) = if metadata.file_type().is_symlink() {
            let target = fs::read_link(&path).map_err(|err| {
                ServerError::Internal(format!(
                    "failed to read snapshot manifest symlink '{}': {err}",
                    path.display()
                ))
            })?;
            let target_bytes = path_os_bytes(target.as_os_str());
            let write =
                cas.write_blob(&target_bytes, BlobOrigin::Local).map_err(map_cas_write_error)?;
            (
                AgentHarborFsManifestEntryKind::Symlink,
                write.hash,
                write.size,
            )
        } else if metadata.is_file() {
            let bytes = fs::read(&path).map_err(|err| {
                ServerError::Internal(format!(
                    "failed to read snapshot manifest file '{}': {err}",
                    path.display()
                ))
            })?;
            let write = cas.write_blob(&bytes, BlobOrigin::Local).map_err(map_cas_write_error)?;
            (AgentHarborFsManifestEntryKind::File, write.hash, write.size)
        } else if metadata.is_dir() {
            (
                AgentHarborFsManifestEntryKind::Directory,
                blake3::hash(b"ah.cas.dir-data.v1").to_hex().to_string(),
                0,
            )
        } else {
            return Err(ServerError::Internal(format!(
                "snapshot manifest path '{}' has unsupported file type",
                path.display()
            )));
        };

        entries.push(AgentHarborFsManifestEntry {
            path: manifest_path,
            kind: kind.clone(),
            hash,
            size,
            mode: manifest_mode(&metadata),
            uid: manifest_uid(&metadata),
            gid: manifest_gid(&metadata),
            mtime_nanos: manifest_mtime_nanos(&metadata),
        });

        if kind == AgentHarborFsManifestEntryKind::Directory {
            collect_manifest_entries_inner(cas, root, &path, entries)?;
        }
    }

    Ok(())
}

fn index_snapshot_content_to_cas(cas: &DiskBlobStore, root: &Path) -> ServerResult<()> {
    let _ = collect_manifest_entries(cas, root)?;
    Ok(())
}

fn normalize_manifest_prefix(prefix: Option<&str>) -> ServerResult<Option<String>> {
    let Some(prefix) = prefix else {
        return Ok(None);
    };
    if prefix.is_empty() {
        return Ok(None);
    }
    if prefix.starts_with('/') || prefix.contains('\\') {
        return Err(ServerError::BadRequest(format!(
            "manifest prefix '{}' must be a relative POSIX path prefix",
            prefix
        )));
    }

    let mut normalized = PathBuf::new();
    for component in Path::new(prefix).components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ServerError::BadRequest(format!(
                    "manifest prefix '{}' must not traverse outside the snapshot",
                    prefix
                )));
            }
        }
    }

    let mut normalized = normalized.to_string_lossy().replace('\\', "/");
    if normalized.is_empty() {
        return Ok(None);
    }
    if prefix.ends_with('/') && !normalized.ends_with('/') {
        normalized.push('/');
    }
    Ok(Some(normalized))
}

fn parse_manifest_cursor(cursor: Option<&str>) -> ServerResult<usize> {
    match cursor {
        None | Some("") => Ok(0),
        Some(cursor) => cursor
            .parse::<usize>()
            .map_err(|_| ServerError::BadRequest(format!("manifest cursor '{cursor}' is invalid"))),
    }
}

fn parse_share_ttl(ttl: &str) -> ServerResult<Duration> {
    let ttl = ttl.trim();
    if ttl.is_empty() {
        return Err(ServerError::BadRequest(
            "AgentHarborFS share ttl cannot be empty".to_string(),
        ));
    }
    let split_at = ttl.find(|ch: char| !ch.is_ascii_digit()).unwrap_or(ttl.len());
    let (amount, unit) = ttl.split_at(split_at);
    if amount.is_empty() {
        return Err(ServerError::BadRequest(format!(
            "invalid AgentHarborFS share ttl '{ttl}'"
        )));
    }
    let amount = amount.parse::<u64>().map_err(|_| {
        ServerError::BadRequest(format!("invalid AgentHarborFS share ttl amount in '{ttl}'"))
    })?;
    if amount == 0 {
        return Err(ServerError::BadRequest(
            "AgentHarborFS share ttl must be greater than zero".to_string(),
        ));
    }
    let seconds = match unit {
        "" | "s" | "sec" | "secs" => Some(amount),
        "m" | "min" | "mins" => amount.checked_mul(60),
        "h" | "hr" | "hrs" => amount.checked_mul(60 * 60),
        "d" | "day" | "days" => amount.checked_mul(24 * 60 * 60),
        _ => {
            return Err(ServerError::BadRequest(format!(
                "unsupported AgentHarborFS share ttl unit in '{ttl}'"
            )));
        }
    }
    .ok_or_else(|| {
        ServerError::BadRequest(format!("AgentHarborFS share ttl '{ttl}' is too large"))
    })?;
    const MAX_TTL_SECS: u64 = 30 * 24 * 60 * 60;
    if seconds > MAX_TTL_SECS {
        return Err(ServerError::BadRequest(
            "AgentHarborFS share ttl must not exceed 30 days".to_string(),
        ));
    }
    Ok(Duration::from_secs(seconds))
}

fn generate_share_bearer_token() -> String {
    let mut bytes = Vec::with_capacity(32);
    bytes.extend_from_slice(Uuid::new_v4().as_bytes());
    bytes.extend_from_slice(Uuid::new_v4().as_bytes());
    format!("ahct_{}", URL_SAFE_NO_PAD.encode(bytes))
}

fn share_token_hash(token: &str) -> String {
    blake3::hash(token.as_bytes()).to_hex().to_string()
}

fn share_token_id_from_hash(token_hash: &str) -> String {
    token_hash.chars().take(32).collect()
}

fn build_agentharborfs_share_url(
    public_base_url: &Url,
    scope: &str,
    identifier: &str,
    token: Option<&str>,
) -> ServerResult<String> {
    let mut url = Url::parse(&format!("agent-harbor://fs/{scope}/{identifier}"))
        .map_err(|err| ServerError::Internal(format!("failed to build share URL: {err}")))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("host", public_base_url.as_str().trim_end_matches('/'));
        if let Some(token) = token {
            pairs.append_pair("token", token);
        }
    }
    Ok(url.to_string())
}

fn map_cas_write_error(err: CasError) -> ServerError {
    ServerError::Internal(format!("failed to write AgentHarborFS CAS blob: {err}"))
}

fn map_cas_read_error(err: CasError, hash: &str) -> ServerError {
    match err {
        CasError::InvalidHash(_) => {
            ServerError::BadRequest(format!("invalid AgentHarborFS b3 blob hash '{hash}'"))
        }
        CasError::MissingBlob(_) => {
            ServerError::NotFound(format!("AgentHarborFS blob '{hash}' not found"))
        }
        CasError::Io { source, .. } if source.kind() == io::ErrorKind::NotFound => {
            ServerError::NotFound(format!("AgentHarborFS blob '{hash}' not found"))
        }
        CasError::HashMismatch { expected, actual } => ServerError::Internal(format!(
            "AgentHarborFS blob '{expected}' failed verification: computed {actual}"
        )),
        err => ServerError::Internal(format!(
            "failed to read AgentHarborFS CAS blob '{hash}': {err}"
        )),
    }
}

#[cfg(unix)]
fn path_os_bytes(path: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_os_bytes(path: &std::ffi::OsStr) -> Vec<u8> {
    path.to_string_lossy().as_bytes().to_vec()
}

#[cfg(unix)]
fn manifest_mode(metadata: &fs::Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    metadata.mode()
}

#[cfg(not(unix))]
fn manifest_mode(metadata: &fs::Metadata) -> u32 {
    if metadata.is_dir() {
        0o040755
    } else if metadata.permissions().readonly() {
        0o100444
    } else {
        0o100644
    }
}

#[cfg(unix)]
fn manifest_uid(metadata: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    Some(metadata.uid())
}

#[cfg(not(unix))]
fn manifest_uid(_metadata: &fs::Metadata) -> Option<u32> {
    None
}

#[cfg(unix)]
fn manifest_gid(metadata: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    Some(metadata.gid())
}

#[cfg(not(unix))]
fn manifest_gid(_metadata: &fs::Metadata) -> Option<u32> {
    None
}

#[cfg(unix)]
fn manifest_mtime_nanos(metadata: &fs::Metadata) -> Option<i128> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.mtime() as i128) * 1_000_000_000 + metadata.mtime_nsec() as i128)
}

#[cfg(not(unix))]
fn manifest_mtime_nanos(metadata: &fs::Metadata) -> Option<i128> {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as i128)
}

fn load_snapshot_record(path: &Path) -> ServerResult<SnapshotRecord> {
    let bytes = fs::read(path).map_err(|err| {
        ServerError::Internal(format!(
            "failed to read snapshot record '{}': {err}",
            path.display()
        ))
    })?;
    serde_json::from_slice(&bytes).map_err(|err| {
        ServerError::Internal(format!(
            "failed to decode snapshot record '{}': {err}",
            path.display()
        ))
    })
}

fn load_branch_record(path: &Path) -> ServerResult<BranchRecord> {
    let bytes = fs::read(path).map_err(|err| {
        ServerError::Internal(format!(
            "failed to read branch record '{}': {err}",
            path.display()
        ))
    })?;
    serde_json::from_slice(&bytes).map_err(|err| {
        ServerError::Internal(format!(
            "failed to decode branch record '{}': {err}",
            path.display()
        ))
    })
}

pub(crate) fn safe_agentharborfs_snapshot_relative_path(path: &str) -> ServerResult<PathBuf> {
    if path.is_empty() {
        return Err(ServerError::BadRequest(
            "snapshot file path must not be empty".to_string(),
        ));
    }
    if path.starts_with('/') || path.contains('\\') {
        return Err(ServerError::BadRequest(format!(
            "snapshot file path '{}' must be a relative POSIX path",
            path
        )));
    }

    let mut normalized = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ServerError::BadRequest(format!(
                    "snapshot file path '{}' must not traverse outside the snapshot",
                    path
                )));
            }
        }
    }

    if normalized.as_os_str().is_empty() {
        return Err(ServerError::BadRequest(
            "snapshot file path must name a file".to_string(),
        ));
    }

    Ok(normalized)
}

fn normalize_expected_head(value: &str) -> ServerResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ServerError::BadRequest(
            "expected branch head must not be empty".to_string(),
        ));
    }
    Ok(trimmed.trim_matches('"').to_string())
}

fn display_posix_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn apply_branch_mutation(root: &Path, mutation: &BranchMutation) -> ServerResult<()> {
    match mutation {
        BranchMutation::WriteFile { path, bytes } => {
            let target = safe_branch_mutation_target(root, path)?;
            ensure_existing_parent_dir(root, path)?;
            if let Ok(metadata) = fs::symlink_metadata(&target) {
                if metadata.is_dir() || metadata.file_type().is_symlink() {
                    return Err(ServerError::Conflict(format!(
                        "BranchFS write target '{}' is not a regular file",
                        display_posix_path(path)
                    )));
                }
            }
            fs::write(&target, bytes).map_err(|err| {
                ServerError::Internal(format!(
                    "failed to write BranchFS file '{}': {err}",
                    target.display()
                ))
            })
        }
        BranchMutation::CreateDirectory { path } => {
            let target = safe_branch_mutation_target(root, path)?;
            ensure_existing_parent_dir(root, path)?;
            if target.exists() {
                return Err(ServerError::Conflict(format!(
                    "BranchFS directory '{}' already exists",
                    display_posix_path(path)
                )));
            }
            fs::create_dir(&target).map_err(|err| {
                ServerError::Internal(format!(
                    "failed to create BranchFS directory '{}': {err}",
                    target.display()
                ))
            })
        }
        BranchMutation::Delete { path } => {
            let target = safe_branch_mutation_target(root, path)?;
            let metadata = fs::symlink_metadata(&target).map_err(|err| {
                if err.kind() == io::ErrorKind::NotFound {
                    ServerError::NotFound(format!(
                        "BranchFS path '{}' not found",
                        display_posix_path(path)
                    ))
                } else {
                    ServerError::Internal(format!(
                        "failed to inspect BranchFS path '{}': {err}",
                        target.display()
                    ))
                }
            })?;
            if metadata.file_type().is_symlink() {
                return Err(ServerError::Conflict(format!(
                    "BranchFS path '{}' is a symlink and cannot be mutated through this API",
                    display_posix_path(path)
                )));
            }
            if metadata.is_dir() {
                fs::remove_dir(&target).map_err(|err| {
                    if err.kind() == io::ErrorKind::DirectoryNotEmpty {
                        ServerError::Conflict(format!(
                            "BranchFS directory '{}' is not empty",
                            display_posix_path(path)
                        ))
                    } else {
                        ServerError::Internal(format!(
                            "failed to delete BranchFS directory '{}': {err}",
                            target.display()
                        ))
                    }
                })
            } else {
                fs::remove_file(&target).map_err(|err| {
                    ServerError::Internal(format!(
                        "failed to delete BranchFS file '{}': {err}",
                        target.display()
                    ))
                })
            }
        }
        BranchMutation::Move {
            from,
            to,
            overwrite,
        } => {
            let source = safe_branch_mutation_target(root, from)?;
            let target = safe_branch_mutation_target(root, to)?;
            ensure_existing_parent_dir(root, to)?;
            let source_metadata = fs::symlink_metadata(&source).map_err(|err| {
                if err.kind() == io::ErrorKind::NotFound {
                    ServerError::NotFound(format!(
                        "BranchFS source path '{}' not found",
                        display_posix_path(from)
                    ))
                } else {
                    ServerError::Internal(format!(
                        "failed to inspect BranchFS source '{}': {err}",
                        source.display()
                    ))
                }
            })?;
            if source_metadata.file_type().is_symlink() {
                return Err(ServerError::Conflict(format!(
                    "BranchFS source path '{}' is a symlink and cannot be moved through this API",
                    display_posix_path(from)
                )));
            }
            if from == to {
                return Err(ServerError::Conflict(format!(
                    "BranchFS source path '{}' and destination path '{}' are the same",
                    display_posix_path(from),
                    display_posix_path(to)
                )));
            }
            if source_metadata.is_dir() && to.starts_with(from) {
                return Err(ServerError::Conflict(format!(
                    "BranchFS directory '{}' cannot be moved into itself",
                    display_posix_path(from)
                )));
            }
            if target.exists() {
                if !overwrite {
                    return Err(ServerError::Conflict(format!(
                        "BranchFS destination '{}' already exists",
                        display_posix_path(to)
                    )));
                }
                remove_empty_branchfs_target(&target, to)?;
            }
            fs::rename(&source, &target).map_err(|err| {
                ServerError::Internal(format!(
                    "failed to move BranchFS path '{}' to '{}': {err}",
                    source.display(),
                    target.display()
                ))
            })
        }
    }
}

fn safe_branch_mutation_target(root: &Path, relative_path: &Path) -> ServerResult<PathBuf> {
    let mut current = root.to_path_buf();
    let components = relative_path.components().collect::<Vec<_>>();
    for (index, component) in components.iter().enumerate() {
        current.push(component.as_os_str());
        if index + 1 == components.len() {
            break;
        }
        let metadata = fs::symlink_metadata(&current).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                ServerError::Conflict(format!(
                    "BranchFS parent path '{}' does not exist",
                    current.display()
                ))
            } else {
                ServerError::Internal(format!(
                    "failed to inspect BranchFS parent '{}': {err}",
                    current.display()
                ))
            }
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(ServerError::Conflict(format!(
                "BranchFS parent path '{}' is not a directory",
                current.display()
            )));
        }
    }
    Ok(current)
}

fn ensure_existing_parent_dir(root: &Path, relative_path: &Path) -> ServerResult<()> {
    let parent = relative_path.parent().filter(|path| !path.as_os_str().is_empty());
    let Some(parent) = parent else {
        return Ok(());
    };
    let parent_path = safe_branch_mutation_target(root, parent)?;
    let metadata = fs::symlink_metadata(&parent_path).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            ServerError::Conflict(format!(
                "BranchFS parent directory '{}' does not exist",
                display_posix_path(parent)
            ))
        } else {
            ServerError::Internal(format!(
                "failed to inspect BranchFS parent directory '{}': {err}",
                parent_path.display()
            ))
        }
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(ServerError::Conflict(format!(
            "BranchFS parent path '{}' is not a directory",
            display_posix_path(parent)
        )));
    }
    Ok(())
}

fn remove_empty_branchfs_target(target: &Path, relative_path: &Path) -> ServerResult<()> {
    let metadata = fs::symlink_metadata(target).map_err(|err| {
        ServerError::Internal(format!(
            "failed to inspect BranchFS destination '{}': {err}",
            target.display()
        ))
    })?;
    if metadata.file_type().is_symlink() {
        return Err(ServerError::Conflict(format!(
            "BranchFS destination '{}' is a symlink and cannot be overwritten",
            display_posix_path(relative_path)
        )));
    }
    if metadata.is_dir() {
        fs::remove_dir(target).map_err(|err| {
            if err.kind() == io::ErrorKind::DirectoryNotEmpty {
                ServerError::Conflict(format!(
                    "BranchFS destination directory '{}' is not empty",
                    display_posix_path(relative_path)
                ))
            } else {
                ServerError::Internal(format!(
                    "failed to remove BranchFS destination directory '{}': {err}",
                    target.display()
                ))
            }
        })
    } else {
        fs::remove_file(target).map_err(|err| {
            ServerError::Internal(format!(
                "failed to remove BranchFS destination '{}': {err}",
                target.display()
            ))
        })
    }
}

fn safe_snapshot_file_metadata(root: &Path, relative_path: &Path) -> ServerResult<fs::Metadata> {
    let mut current = root.to_path_buf();
    let components = relative_path.components().collect::<Vec<_>>();
    for (index, component) in components.iter().enumerate() {
        current.push(component.as_os_str());
        let metadata = fs::symlink_metadata(&current).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                ServerError::NotFound(format!(
                    "snapshot file '{}' not found",
                    relative_path.display()
                ))
            } else {
                ServerError::Internal(format!(
                    "failed to inspect snapshot file '{}': {err}",
                    current.display()
                ))
            }
        })?;
        if metadata.file_type().is_symlink() {
            return Err(ServerError::BadRequest(format!(
                "snapshot file path '{}' must not resolve through symlinks",
                relative_path.display()
            )));
        }
        if index + 1 < components.len() {
            if !metadata.is_dir() {
                return Err(ServerError::NotFound(format!(
                    "snapshot file '{}' not found",
                    relative_path.display()
                )));
            }
        } else if !metadata.is_file() {
            return Err(ServerError::BadRequest(format!(
                "snapshot file '{}' is not a regular file",
                relative_path.display()
            )));
        } else {
            return Ok(metadata);
        }
    }

    Err(ServerError::BadRequest(
        "snapshot file path must name a file".to_string(),
    ))
}

fn snapshot_file_content_type(path: &Path, bytes: &[u8]) -> String {
    if std::str::from_utf8(bytes).is_ok() {
        return "text/plain; charset=utf-8".to_string();
    }

    mime_guess::from_path(path)
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_string()
}

fn sqlite_database_path(database_path: &str) -> Option<PathBuf> {
    if database_path.starts_with("postgres:") || database_path.starts_with("postgresql:") {
        return None;
    }

    let path = database_path
        .strip_prefix("sqlite:")
        .unwrap_or(database_path)
        .trim_start_matches("file:");
    if path == ":memory:" {
        return Some(PathBuf::from(":memory:"));
    }
    Some(PathBuf::from(path))
}

fn ensure_snapshot_content_exists(path: &Path, local_id: &str) -> ServerResult<()> {
    if path.is_dir() {
        return Ok(());
    }

    Err(ServerError::NotFound(format!(
        "snapshot '{}' content not found",
        local_id
    )))
}

fn copy_dir_all(source: &Path, target: &Path) -> ServerResult<()> {
    fs::create_dir_all(target).map_err(|err| {
        ServerError::Internal(format!(
            "failed to create snapshot diff input '{}': {err}",
            target.display()
        ))
    })?;
    for entry in fs::read_dir(source).map_err(|err| {
        ServerError::Internal(format!(
            "failed to read snapshot content '{}': {err}",
            source.display()
        ))
    })? {
        let entry = entry.map_err(|err| {
            ServerError::Internal(format!("failed to read snapshot content entry: {err}"))
        })?;
        let source_path = entry.path();
        let target_path = target.join(entry.file_name());
        let file_type = entry.file_type().map_err(|err| {
            ServerError::Internal(format!(
                "failed to inspect snapshot content '{}': {err}",
                source_path.display()
            ))
        })?;
        if file_type.is_dir() {
            copy_dir_all(&source_path, &target_path)?;
        } else if file_type.is_file() {
            fs::copy(&source_path, &target_path).map_err(|err| {
                ServerError::Internal(format!(
                    "failed to copy snapshot content '{}' to '{}': {err}",
                    source_path.display(),
                    target_path.display()
                ))
            })?;
        } else if file_type.is_symlink() {
            copy_symlink(&source_path, &target_path)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_symlink(source: &Path, target: &Path) -> ServerResult<()> {
    std::os::unix::fs::symlink(
        fs::read_link(source).map_err(|err| {
            ServerError::Internal(format!(
                "failed to read snapshot symlink '{}': {err}",
                source.display()
            ))
        })?,
        target,
    )
    .map_err(|err| {
        ServerError::Internal(format!(
            "failed to copy snapshot symlink '{}' to '{}': {err}",
            source.display(),
            target.display()
        ))
    })
}

#[cfg(not(unix))]
fn copy_symlink(source: &Path, _target: &Path) -> ServerResult<()> {
    Err(ServerError::Internal(format!(
        "snapshot symlink '{}' cannot be copied on this platform",
        source.display()
    )))
}

fn remove_file_if_exists(path: PathBuf) -> ServerResult<()> {
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ServerError::Internal(format!(
            "failed to remove snapshot file '{}': {err}",
            path.display()
        ))),
    }
}

fn remove_dir_all_if_exists(path: impl AsRef<Path>) -> ServerResult<()> {
    let path = path.as_ref();
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ServerError::Internal(format!(
            "failed to remove snapshot directory '{}': {err}",
            path.display()
        ))),
    }
}

fn remove_dir_all_if_exists_retry(path: impl AsRef<Path>) -> ServerResult<()> {
    let path = path.as_ref();
    let mut last_err = None;
    for _ in 0..80 {
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
    let err = last_err
        .map(|err| err.to_string())
        .unwrap_or_else(|| "unknown removal error".to_string());
    Err(ServerError::Internal(format!(
        "failed to remove snapshot directory '{}': {err}",
        path.display()
    )))
}

fn remove_path_if_exists(path: &Path) -> ServerResult<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => remove_dir_all_if_exists(path),
        Ok(_) => remove_file_if_exists(path.to_path_buf()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ServerError::Internal(format!(
            "failed to inspect snapshot path '{}': {err}",
            path.display()
        ))),
    }
}

fn map_fs_error(err: FsError) -> ServerError {
    match err {
        FsError::NotFound => ServerError::NotFound("snapshot not found".to_string()),
        FsError::InvalidArgument => {
            ServerError::BadRequest("invalid AgentHarborFS snapshot request".to_string())
        }
        FsError::Busy => ServerError::BadRequest("snapshot is still in use".to_string()),
        other => ServerError::Internal(format!("AgentHarborFS snapshot error: {}", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn import_url_rejects_host_id_without_rendezvous_config() {
        let err = parse_import_url(
            "agent-harbor://fs/branch/branch-1?host=acme.ah.example.com",
            None,
            false,
        )
        .expect_err("host id imports require rendezvous.url");
        assert!(
            err.to_string().contains("ah config set rendezvous.url"),
            "unexpected error: {err}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn import_url_query_tokens_are_policy_controlled() {
        let url = "agent-harbor://fs/branch/branch-1?host=http://127.0.0.1:3000&token=url-token";
        let hardened = parse_import_url(url, None, false)
            .expect("loopback import URL should parse without query token support");
        assert_eq!(
            hardened.token, None,
            "multi-tenant imports must ignore bearer tokens embedded in URLs"
        );

        let legacy = parse_import_url(url, None, true)
            .expect("single-user compatibility still accepts tokenized import URLs");
        assert_eq!(legacy.token.as_deref(), Some("url-token"));
    }

    /// The service's workspace cores are persistent stores under its storage
    /// root: a snapshot taken by one service instance is deleted from the
    /// store by the next one, so nothing accumulates across restarts.
    #[test]
    #[serial_test::parallel(env)]
    fn a_restarted_service_deletes_snapshots_from_the_persistent_store() {
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let storage = tempfile::tempdir().expect("storage tempdir");
        fs::write(workspace.path().join("file.txt"), b"content\n").expect("write workspace file");
        let request = |name: &str| CreateAgentHarborFsSnapshot {
            workspace_path: workspace.path().to_string_lossy().to_string(),
            session_id: None,
            branch_id: None,
            name: Some(name.to_string()),
            org_id: None,
        };
        let (first, second) = {
            let service =
                AgentHarborFsSnapshotService::new_with_storage_root(storage.path().to_path_buf())
                    .expect("service");
            let first = service.create_snapshot(request("first")).expect("first snapshot");
            let second = service.create_snapshot(request("second")).expect("second snapshot");
            (first, second)
        };
        let stores = storage.path().join("stores");
        assert_eq!(fs::read_dir(&stores).expect("stores dir").count(), 1);
        let store = fs::read_dir(&stores).unwrap().next().unwrap().unwrap().path();

        let service =
            AgentHarborFsSnapshotService::new_with_storage_root(storage.path().to_path_buf())
                .expect("restarted service");
        service.delete_snapshot(&first.id).expect("delete the first snapshot");
        drop(service);

        // Only the second snapshot is left in the store.
        let core = FsCore::new(FsConfig {
            backstore: BackstoreMode::Persistent { root: store },
            overlay: OverlayConfig {
                enabled: true,
                // The service's own spelling of the workspace (no verbatim-path
                // prefix on Windows), which the store's fingerprint records.
                lower_root: Some(dunce::canonicalize(workspace.path()).unwrap()),
                materialization: MaterializationMode::Eager,
                ..OverlayConfig::default()
            },
            ..FsConfig::default()
        })
        .expect("reopen the workspace store");
        let ids: Vec<String> =
            core.snapshot_list().into_iter().map(|(id, _)| id.to_string()).collect();
        assert_eq!(ids, vec![second.id.clone()]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn deleting_branch_revokes_share_tokens_for_deleted_branch() {
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        fs::write(workspace.path().join("secret.txt"), b"tenant secret\n")
            .expect("write workspace file");
        let service = AgentHarborFsSnapshotService::new();
        let snapshot = service
            .create_snapshot(CreateAgentHarborFsSnapshot {
                workspace_path: workspace.path().to_string_lossy().to_string(),
                session_id: None,
                branch_id: None,
                name: Some("base".to_string()),
                org_id: Some("tenant-a".to_string()),
            })
            .expect("create snapshot");
        let branch = service
            .create_branch(CreateAgentHarborFsBranch {
                from_snapshot: snapshot.id.clone(),
                session_id: None,
                name: Some("shared branch".to_string()),
                workspace_path: None,
                org_id: Some("tenant-a".to_string()),
            })
            .expect("create branch");
        let public_base_url = Url::parse("https://agent-harbor.example/").expect("base URL");
        let share = service
            .create_share(
                CreateAgentHarborFsShareRequest {
                    identifier: branch.id.clone(),
                    scope: "branch".to_string(),
                    ttl: "5m".to_string(),
                },
                &public_base_url,
                Some("tenant-a".to_string()),
                false,
            )
            .expect("create share");

        service
            .authorize_share_manifest(&share.token, "branch", &branch.id)
            .expect("fresh share token should authorize branch manifest");
        service.delete_branch(&branch.id).expect("delete branch");
        let err = service
            .authorize_share_manifest(&share.token, "branch", &branch.id)
            .expect_err("deleted branch must revoke existing share token");
        assert!(
            matches!(err, ServerError::Forbidden(_)),
            "deleted branch share token should fail at the capability boundary, got {err:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn deleting_import_revokes_share_tokens_for_imported_branch() {
        let service = AgentHarborFsSnapshotService::new();
        let import_root = tempfile::tempdir().expect("import tempdir");
        let mount_path = import_root.path().join("mount");
        fs::create_dir_all(&mount_path).expect("create import mount dir");
        let import_id = "import-share-cleanup".to_string();
        let branch_id = "imported-branch-share-cleanup".to_string();
        let manifest = AgentHarborFsManifestResponse {
            version: 1,
            source_kind: "branch".to_string(),
            source_id: "source-branch".to_string(),
            snapshot_id: "source-snapshot".to_string(),
            algorithm: "b3".to_string(),
            manifest_hash: "empty-manifest".to_string(),
            entries: Vec::new(),
            total_entries: 0,
            next_cursor: None,
        };
        let runtime = Arc::new(
            ImportedBranchRuntime::new(ImportedBranchRuntimeConfig {
                import_id: import_id.clone(),
                branch_id: branch_id.clone(),
                source_base_url: Url::parse("https://agent-harbor.example/")
                    .expect("source base URL"),
                ahr_offline_source: false,
                token: None,
                source_host_id: None,
                proxy_mode: None,
                manifest,
                cas: service.cas.clone(),
                blob_trust: ImportBlobTrust::Possessed(BTreeSet::new()),
            })
            .expect("import runtime"),
        );
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let mount_session = ImportMountSession::MaterializedDirectory;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let mount_session = ImportMountSession;
        let imported = ImportedBranch {
            import_id: import_id.clone(),
            branch_id: branch_id.clone(),
            org_id: Some("tenant-a".to_string()),
            mount_path: mount_path.clone(),
            runtime,
            _mount_session: mount_session,
        };
        let token = "imported-branch-share-token";
        let token_hash = share_token_hash(token);
        let token_id = share_token_id_from_hash(&token_hash);

        {
            let mut state = service.state.lock().expect("snapshot service state");
            state.imports_by_branch.insert(branch_id.clone(), import_id.clone());
            state.imports.insert(import_id.clone(), imported);
            state.share_tokens_by_hash.insert(
                token_hash.clone(),
                ShareTokenRecord {
                    scope: ShareScope::Branch,
                    identifier: branch_id.clone(),
                    org_id: Some("tenant-a".to_string()),
                    expires_at_unix_ms: AgentHarborFsSnapshotService::now_unix_ms() + 300_000,
                    revoked: false,
                },
            );
            state.share_token_hashes_by_id.insert(token_id.clone(), token_hash.clone());
        }

        service
            .authorize_share_manifest(token, "branch", &branch_id)
            .expect("injected share token should authorize before import deletion");
        service.delete_import(&import_id, "tenant-a", false).expect("delete import");
        let err = service
            .authorize_share_manifest(token, "branch", &branch_id)
            .expect_err("deleted import must revoke branch-scoped share token");
        assert!(
            matches!(err, ServerError::Forbidden(_)),
            "deleted import share token should fail at the capability boundary, got {err:?}"
        );
        let state = service.state.lock().expect("snapshot service state");
        assert!(
            !state.share_tokens_by_hash.contains_key(&token_hash),
            "delete_import must remove stale imported-branch token hashes"
        );
        assert!(
            !state.share_token_hashes_by_id.contains_key(&token_id),
            "delete_import must remove stale imported-branch token id index entries"
        );
    }

    /// A file, directory or symlink of an S1 test payload: its manifest kind,
    /// its bytes, and whether the payload carries them.
    struct S1Entry<'a> {
        path: &'a str,
        kind: AgentHarborFsManifestEntryKind,
        bytes: &'a [u8],
        carried: bool,
    }

    /// An uploaded AHR payload: a manifest naming `entries`, carrying the blobs
    /// of the entries marked `carried`. The manifest is the uploader's claim;
    /// nothing ties its hashes to the bytes it carries.
    fn s1_payload(source_id: &str, entries: &[S1Entry<'_>]) -> AhrSnapshotPayload {
        let manifest_entries = entries
            .iter()
            .map(|entry| AgentHarborFsManifestEntry {
                path: entry.path.to_string(),
                kind: entry.kind.clone(),
                hash: blake3::hash(entry.bytes).to_hex().to_string(),
                size: entry.bytes.len() as u64,
                mode: match entry.kind {
                    AgentHarborFsManifestEntryKind::Directory => 0o755,
                    AgentHarborFsManifestEntryKind::Symlink => 0o777,
                    AgentHarborFsManifestEntryKind::File => 0o644,
                },
                uid: None,
                gid: None,
                mtime_nanos: None,
            })
            .collect::<Vec<_>>();
        let blobs = entries
            .iter()
            .filter(|entry| entry.carried)
            .map(|entry| {
                let hash = blake3::hash(entry.bytes).to_hex().to_string();
                (
                    hash.clone(),
                    SnapshotBlobPayload {
                        algorithm: "b3".to_string(),
                        hash,
                        bytes: entry.bytes.to_vec(),
                    },
                )
            })
            .collect();
        AhrSnapshotPayload {
            manifest: AgentHarborFsManifestResponse {
                version: 1,
                source_kind: "branch".to_string(),
                source_id: source_id.to_string(),
                snapshot_id: format!("s1-snapshot-{source_id}"),
                algorithm: "b3".to_string(),
                manifest_hash: format!("s1-manifest-{source_id}"),
                total_entries: manifest_entries.len(),
                entries: manifest_entries,
                next_cursor: None,
            },
            blobs,
            index: Default::default(),
            read_evidence: Default::default(),
        }
    }

    /// The mount session of an import a test registers without a filesystem
    /// mount (import mounts are not implemented on Windows).
    fn s1_unmounted_session() -> ImportMountSession {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            ImportMountSession::MaterializedDirectory
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            ImportMountSession
        }
    }

    /// `POST /api/v1/agentharborfs/imports/ahr` for `org_id`, through the
    /// production upload path up to the filesystem mount.
    fn s1_upload(
        service: &AgentHarborFsSnapshotService,
        payload: AhrSnapshotPayload,
        org_id: &str,
    ) -> ServerResult<CreateAgentHarborFsImportResponse> {
        let branch_id = branch_id_for_ahr_payload(&payload);
        let source_url = format!("agent-harbor://fs/ahr/{}", payload.manifest.manifest_hash);
        let prepared = service.prepare_ahr_import(
            payload,
            branch_id,
            source_url,
            offline_ahr_source_url()?,
            Some(org_id.to_string()),
        )?;
        service.register_import(prepared, s1_unmounted_session())
    }

    /// Batch S1, item 2 (`specs/Hosted-Tenant-Isolation.md` design rule 12):
    /// an uploaded AHR manifest credits its uploader only with the blobs the
    /// upload carried. Org B uploads a manifest naming the hash of org A's
    /// content, which org B never had; the blob store holds those bytes (org A
    /// stored them), and no route may hand them, or their presence, to org B.
    #[test]
    #[serial_test::parallel(env)]
    fn an_uploaded_ahr_manifest_reads_only_the_blobs_its_upload_carried() {
        let storage = tempfile::tempdir().expect("storage tempdir");
        let service =
            AgentHarborFsSnapshotService::new_with_storage_root(storage.path().join("service"))
                .expect("service");
        let secret: &[u8] = b"S1: org A's secret content\n";
        let secret_hash = blake3::hash(secret).to_hex().to_string();
        let own: &[u8] = b"S1: org B's own content\n";
        let own_hash = blake3::hash(own).to_hex().to_string();

        // Org A stores its content: a full AHR import of its own.
        let org_a = s1_upload(
            &service,
            s1_payload(
                "s1-org-a",
                &[S1Entry {
                    path: "secret.txt",
                    kind: AgentHarborFsManifestEntryKind::File,
                    bytes: secret,
                    carried: true,
                }],
            ),
            "org-a",
        )
        .expect("org A imports its own content");
        // Org B names org A's hash without carrying it, beside a file it does carry.
        let org_b = s1_upload(
            &service,
            s1_payload(
                "s1-org-b",
                &[
                    S1Entry {
                        path: "stolen.txt",
                        kind: AgentHarborFsManifestEntryKind::File,
                        bytes: secret,
                        carried: false,
                    },
                    S1Entry {
                        path: "own.txt",
                        kind: AgentHarborFsManifestEntryKind::File,
                        bytes: own,
                        carried: true,
                    },
                ],
            ),
            "org-b",
        )
        .expect("org B's upload is accepted (a slim payload is legitimate)");

        let mut leaks = Vec::new();
        // `GET /api/v1/agentharborfs/blobs/b3/{hash}` for org B.
        if service
            .blob_visible_to_tenant("b3", &secret_hash, "org-b", false)
            .expect("blob visibility")
        {
            leaks.push("the blob route serves org A's blob to org B".to_string());
        }
        // `GET /api/v1/agentharborfs/branches/{id}/ahr` of org B's import.
        match service.export_branch_ahr(&org_b.branch_id, AgentHarborFsAhrIncludeSnapshot::Full) {
            Ok(export) => {
                let staged = tempfile::NamedTempFile::new().expect("stage the export");
                fs::write(staged.path(), &export.bytes).expect("write the export");
                let carried = AhrSnapshotPayloadReader::new(staged.path())
                    .read_payload()
                    .expect("read the export")
                    .expect("the export carries a payload");
                if carried.blobs.contains_key(&secret_hash) {
                    leaks.push("org B's import exports org A's blob".to_string());
                }
            }
            Err(error) => {
                assert!(
                    error.to_string().contains("not carried"),
                    "the export must refuse because the blob was never carried: {error}"
                );
            }
        }
        // `GET /api/v1/agentharborfs/branches/{id}/status`: a presence oracle.
        let status = service.branch_status(&org_b.branch_id).expect("org B's import status");
        if !status.fetch.missing_blobs.contains(&secret_hash) {
            leaks.push(format!(
                "org B's import status reports org A's blob as present: {:?}",
                status.fetch
            ));
        }
        // `POST /api/v1/agentharborfs/branches/{id}/prefetch`: the same oracle.
        match service.prefetch_branch(&org_b.branch_id, &AgentHarborFsPrefetchRequest::default()) {
            Ok(prefetch) if prefetch.already_local_blobs > 1 => leaks.push(format!(
                "org B's prefetch counts org A's blob as already local: {prefetch:?}"
            )),
            Ok(_) => {}
            Err(error) => assert!(
                error.to_string().contains("not carried"),
                "the prefetch must fail only because the blob was never carried: {error}"
            ),
        }
        // A branch-scoped share capability over org B's import, used for the
        // blob route. `create_share` does not issue one for an import branch
        // today, so the capability is installed the way
        // `deleting_import_revokes_share_tokens_for_imported_branch` installs
        // it; what is under test is what such a capability grants.
        let share_token = "s1-import-share-token";
        {
            let token_hash = share_token_hash(share_token);
            let mut state = service.state.lock().expect("snapshot service state");
            state
                .share_token_hashes_by_id
                .insert(share_token_id_from_hash(&token_hash), token_hash.clone());
            state.share_tokens_by_hash.insert(
                token_hash,
                ShareTokenRecord {
                    scope: ShareScope::Branch,
                    identifier: org_b.branch_id.clone(),
                    org_id: Some("org-b".to_string()),
                    expires_at_unix_ms: AgentHarborFsSnapshotService::now_unix_ms() + 300_000,
                    revoked: false,
                },
            );
        }
        if service.authorize_share_blob(share_token, "b3", &secret_hash).is_ok() {
            leaks.push("org B's share of its import authorizes org A's blob".to_string());
        }
        assert!(
            leaks.is_empty(),
            "an uploaded manifest made org A's content readable by org B:\n{}",
            leaks.join("\n")
        );

        // Controls: each organization still reads what it actually stored.
        assert!(
            service
                .blob_visible_to_tenant("b3", &secret_hash, "org-a", false)
                .expect("blob visibility"),
            "org A must read its own blob"
        );
        assert!(
            service
                .blob_visible_to_tenant("b3", &own_hash, "org-b", false)
                .expect("blob visibility"),
            "org B must read the blob its upload carried"
        );
        service
            .authorize_share_blob(share_token, "b3", &own_hash)
            .expect("org B's share authorizes the blob it carried");
        let status_a = service.branch_status(&org_a.branch_id).expect("org A's import status");
        assert!(
            status_a.fetch.missing_blobs.is_empty(),
            "org A's carried blob is present: {:?}",
            status_a.fetch
        );
    }

    /// Batch S1, item 2: an import manifest whose entry lies under a symlink
    /// entry is refused before anything is materialized. Writing `link/x`
    /// through `link -> <dir>` would follow the link out of the import's mount.
    #[test]
    #[serial_test::parallel(env)]
    fn an_import_manifest_entry_under_a_symlink_entry_is_refused() {
        let storage = tempfile::tempdir().expect("storage tempdir");
        let service =
            AgentHarborFsSnapshotService::new_with_storage_root(storage.path().join("service"))
                .expect("service");
        let outside = tempfile::tempdir().expect("a directory outside the import");
        let target = outside.path().to_string_lossy().to_string();
        for (label, entries) in [
            (
                "file under a symlink",
                vec![
                    S1Entry {
                        path: "link",
                        kind: AgentHarborFsManifestEntryKind::Symlink,
                        bytes: target.as_bytes(),
                        carried: true,
                    },
                    S1Entry {
                        path: "link/escaped.txt",
                        kind: AgentHarborFsManifestEntryKind::File,
                        bytes: b"S1: written through the link\n",
                        carried: true,
                    },
                ],
            ),
            (
                "file under a file",
                vec![
                    S1Entry {
                        path: "plain",
                        kind: AgentHarborFsManifestEntryKind::File,
                        bytes: b"S1: a file\n",
                        carried: true,
                    },
                    S1Entry {
                        path: "plain/child.txt",
                        kind: AgentHarborFsManifestEntryKind::File,
                        bytes: b"S1: a child of a file\n",
                        carried: true,
                    },
                ],
            ),
            (
                "the same path twice",
                vec![
                    S1Entry {
                        path: "twice",
                        kind: AgentHarborFsManifestEntryKind::Directory,
                        bytes: b"twice",
                        carried: false,
                    },
                    S1Entry {
                        path: "twice",
                        kind: AgentHarborFsManifestEntryKind::Symlink,
                        bytes: target.as_bytes(),
                        carried: true,
                    },
                ],
            ),
        ] {
            let uploaded = s1_upload(&service, s1_payload("s1-symlink", &entries), "org-b");
            let error = uploaded.expect_err(&format!(
                "an import manifest with a {label} must be refused"
            ));
            assert!(
                matches!(error, ServerError::BadRequest(_)),
                "the {label} refusal is the uploader's error: {error:?}"
            );
            for entry in entries.iter().filter(|entry| entry.carried) {
                let hash = blake3::hash(entry.bytes).to_hex().to_string();
                assert!(
                    !service.cas.has_blob(&hash).expect("query the blob store"),
                    "the refused {label} manifest stored its blob for '{}'",
                    entry.path
                );
            }
        }
    }

    /// Batch S1, item 2, on a server without FUSE
    /// (`materialize_static_import_tree`): an uploaded manifest that places a
    /// file under a symlink entry pointing outside the import never writes
    /// there.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[serial_test::parallel(env)]
    fn static_import_materialization_never_writes_through_a_symlink() {
        let storage = tempfile::tempdir().expect("storage tempdir");
        let service =
            AgentHarborFsSnapshotService::new_with_storage_root(storage.path().join("service"))
                .expect("service");
        let outside = tempfile::tempdir().expect("a directory outside the import");
        let target = outside.path().to_string_lossy().to_string();
        let payload = s1_payload(
            "s1-static",
            &[
                S1Entry {
                    path: "link",
                    kind: AgentHarborFsManifestEntryKind::Symlink,
                    bytes: target.as_bytes(),
                    carried: true,
                },
                S1Entry {
                    path: "link/escaped.txt",
                    kind: AgentHarborFsManifestEntryKind::File,
                    bytes: b"S1: written through the link\n",
                    carried: true,
                },
            ],
        );
        let result = s1_upload(&service, payload, "org-b").and_then(|imported| {
            let runtime = service
                .import_runtime_for_branch(&imported.branch_id)?
                .expect("the import is registered");
            materialize_static_import_tree(runtime, Path::new(&imported.mount_path))
        });
        assert!(
            !outside.path().join("escaped.txt").exists(),
            "the import wrote outside its mount: {result:?}"
        );
        assert!(result.is_err(), "the escaping manifest must be refused");
    }

    /// Batch S1, item 2, the materialization's own guard: a static import
    /// never writes through a link it meets on disk, even when the manifest is
    /// valid. On a case-insensitive filesystem (the macOS default) a symlink
    /// entry `A` and a file entry `a/x` pass `validate_import_manifest_shape`,
    /// which compares paths exactly, and the filesystem then resolves `a` to
    /// the link. The test reproduces that resolution on any filesystem by
    /// placing the link at `a` itself before materializing the valid manifest
    /// `a/x`.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[serial_test::parallel(env)]
    fn static_import_materialization_never_follows_a_link_on_disk() {
        let storage = tempfile::tempdir().expect("storage tempdir");
        let service =
            AgentHarborFsSnapshotService::new_with_storage_root(storage.path().join("service"))
                .expect("service");
        let outside = tempfile::tempdir().expect("a directory outside the import");
        for (label, path) in [
            ("a parent", "a/escaped.txt"),
            ("a grandparent", "a/b/escaped.txt"),
        ] {
            let imported = s1_upload(
                &service,
                s1_payload(
                    &format!("s1-aliased-{}", path.matches('/').count()),
                    &[S1Entry {
                        path,
                        kind: AgentHarborFsManifestEntryKind::File,
                        bytes: b"S1: written through an aliased link\n",
                        carried: true,
                    }],
                ),
                "org-b",
            )
            .expect("the manifest is a valid tree");
            let mount = PathBuf::from(&imported.mount_path);
            fs::create_dir_all(&mount).expect("create the import root");
            std::os::unix::fs::symlink(outside.path(), mount.join("a"))
                .expect("place the aliasing link");
            let runtime = service
                .import_runtime_for_branch(&imported.branch_id)
                .expect("look up the import")
                .expect("the import is registered");
            let result = materialize_static_import_tree(runtime, &mount);
            let escaped = fs::read_dir(outside.path())
                .expect("list the outside directory")
                .map(|entry| entry.expect("outside entry").path())
                .collect::<Vec<_>>();
            assert!(
                escaped.is_empty(),
                "materializing through {label} link wrote outside the import: {escaped:?} \
                 ({result:?})"
            );
            assert!(
                matches!(result, Err(ServerError::BadRequest(_))),
                "a path through {label} link is the manifest's error: {result:?}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn deleting_snapshot_revokes_share_tokens_for_deleted_snapshot() {
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        fs::write(workspace.path().join("secret.txt"), b"tenant secret\n")
            .expect("write workspace file");
        let service = AgentHarborFsSnapshotService::new();
        let snapshot = service
            .create_snapshot(CreateAgentHarborFsSnapshot {
                workspace_path: workspace.path().to_string_lossy().to_string(),
                session_id: None,
                branch_id: None,
                name: Some("base".to_string()),
                org_id: Some("tenant-a".to_string()),
            })
            .expect("create snapshot");
        let public_base_url = Url::parse("https://agent-harbor.example/").expect("base URL");
        let share = service
            .create_share(
                CreateAgentHarborFsShareRequest {
                    identifier: snapshot.id.clone(),
                    scope: "snapshot".to_string(),
                    ttl: "5m".to_string(),
                },
                &public_base_url,
                Some("tenant-a".to_string()),
                false,
            )
            .expect("create share");

        service
            .authorize_share_manifest(&share.token, "snapshot", &snapshot.id)
            .expect("fresh share token should authorize snapshot manifest");
        service.delete_snapshot(&snapshot.id).expect("delete snapshot");
        let err = service
            .authorize_share_manifest(&share.token, "snapshot", &snapshot.id)
            .expect_err("deleted snapshot must revoke existing share token");
        assert!(
            matches!(err, ServerError::Forbidden(_)),
            "deleted snapshot share token should fail at the capability boundary, got {err:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rendezvous_directory_proxy_response_selects_proxy_endpoint_and_headers() {
        let resolved = resolved_import_host_from_directory(
            "acme.ah.example.com",
            RendezvousHostResponse {
                endpoint: Some("http://10.0.0.5:3001".to_string()),
                token: Some("directory-token".to_string()),
                proxy: Some(RendezvousProxyResponse {
                    endpoint: Some("https://proxy.example.com".to_string()),
                    proxy_mode: Some("relay".to_string()),
                    token: None,
                    source_host_id: None,
                }),
                proxy_endpoint: None,
                proxy_mode: None,
            },
        )
        .expect("proxy directory response should resolve");

        assert_eq!(
            resolved.source_base_url.as_str(),
            "https://proxy.example.com/"
        );
        assert_eq!(resolved.token.as_deref(), Some("directory-token"));
        assert_eq!(
            resolved.source_host_id.as_deref(),
            Some("acme.ah.example.com")
        );
        assert_eq!(resolved.proxy_mode.as_deref(), Some("relay"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rendezvous_directory_direct_response_selects_endpoint_and_token() {
        let resolved = resolved_import_host_from_directory(
            "acme.ah.example.com",
            RendezvousHostResponse {
                endpoint: Some("https://source.example.com".to_string()),
                token: Some("direct-token".to_string()),
                proxy: None,
                proxy_endpoint: None,
                proxy_mode: None,
            },
        )
        .expect("direct directory response should resolve");

        assert_eq!(
            resolved.source_base_url.as_str(),
            "https://source.example.com/"
        );
        assert_eq!(resolved.token.as_deref(), Some("direct-token"));
        assert_eq!(resolved.source_host_id, None);
        assert_eq!(resolved.proxy_mode, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn import_fetch_request_applies_auth_and_proxy_headers_for_ahr_fetches() {
        let client = reqwest::blocking::Client::new();
        let request = import_fetch_request(
            client.get("https://proxy.example.com/api/v1/agentharborfs/branches/branch-1/ahr"),
            Some("capability-token"),
            Some("source-host.example"),
            Some("relay"),
        )
        .build()
        .expect("request builder should succeed");

        let headers = request.headers();
        assert_eq!(
            headers
                .get(reqwest::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok()),
            Some("Bearer capability-token")
        );
        assert_eq!(
            headers.get("X-Agent-Harbor-Source-Host").and_then(|value| value.to_str().ok()),
            Some("source-host.example")
        );
        assert_eq!(
            headers.get("X-Agent-Harbor-Proxy-Mode").and_then(|value| value.to_str().ok()),
            Some("relay")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn macos_macfuse_loaded_detection_matches_extension_names() {
        assert!(macos_loaded_extensions_include_macfuse(
            "com.github.osxfuse.filesystems.osxfuse 4.8.3"
        ));
        assert!(macos_loaded_extensions_include_macfuse(
            "io.macfuse.filesystems.macfuse 5.0.0"
        ));
        assert!(!macos_loaded_extensions_include_macfuse(
            "com.apple.filesystems.apfs"
        ));
    }
}
