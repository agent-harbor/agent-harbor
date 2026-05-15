// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS-backed task-management snapshot service.

use crate::{
    config::ServerConfig,
    error::{ServerError, ServerResult},
};
use agentfs_cas::{BlobOrigin, BlobStore, CasError, DiskBlobStore};
use agentfs_core::{
    AgentFsSnapshotIdentifier, AgentFsSnapshotMetadata as CoreSnapshotMetadata, BranchId, FsConfig,
    FsCore, FsError, MaterializationMode, SnapshotId,
    config::{BackstoreMode, OverlayConfig},
};
use ah_rest_api_contract::{
    AgentFsBranchDiffResponse, AgentFsBranchInfo, AgentFsBranchReference,
    AgentFsBranchStatusResponse, AgentFsFetchStatus, AgentFsManifestEntry,
    AgentFsManifestEntryKind, AgentFsManifestQuery, AgentFsManifestResponse,
    AgentFsMaterializationStatus, DeleteAgentFsBranchResponse, DeleteSnapshotResponse,
    ListAgentFsBranchesQuery, ListAgentFsBranchesResponse, ListSnapshotsQuery,
    ListSnapshotsResponse, SnapshotDiffFileStat, SnapshotDiffResponse, SnapshotMetadata,
    SnapshotReference,
};
use chrono::{TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::Command,
    str::FromStr,
    sync::Mutex,
};
use uuid::Uuid;

/// Inputs needed to create a task-management snapshot.
#[derive(Debug, Clone)]
pub struct CreateAgentFsSnapshot {
    pub workspace_path: String,
    pub session_id: Option<String>,
    pub branch_id: Option<String>,
    pub name: Option<String>,
}

/// Inputs needed to create a task-management AgentFS branch.
#[derive(Debug, Clone)]
pub struct CreateAgentFsBranch {
    pub from_snapshot: String,
    pub session_id: Option<String>,
    pub name: Option<String>,
    pub workspace_path: Option<String>,
}

/// Persisted snapshot file bytes returned to the HTTP layer.
#[derive(Debug, Clone)]
pub struct AgentFsFileContent {
    pub path: String,
    pub snapshot_id: String,
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub size_bytes: u64,
    pub binary: bool,
}

/// CAS blob bytes returned to the HTTP layer.
#[derive(Debug, Clone)]
pub struct AgentFsBlobContent {
    pub algorithm: String,
    pub hash: String,
    pub bytes: Vec<u8>,
}

/// Production abstraction used by REST handlers.
pub trait AgentFsSnapshotManager: Send + Sync {
    fn create_snapshot(&self, request: CreateAgentFsSnapshot) -> ServerResult<SnapshotMetadata>;
    fn list_snapshots(&self, query: &ListSnapshotsQuery) -> ServerResult<ListSnapshotsResponse>;
    fn get_snapshot(&self, id: &str) -> ServerResult<SnapshotMetadata>;
    fn delete_snapshot(&self, id: &str) -> ServerResult<DeleteSnapshotResponse>;
    fn diff_snapshots(&self, id: &str, against: &str) -> ServerResult<SnapshotDiffResponse>;
    fn read_snapshot_file(&self, id: &str, path: &str) -> ServerResult<AgentFsFileContent>;
    fn materialize_snapshot(&self, id: &str, target_path: &Path) -> ServerResult<SnapshotMetadata>;
    fn create_branch(&self, request: CreateAgentFsBranch) -> ServerResult<AgentFsBranchInfo>;
    fn list_branches(
        &self,
        query: &ListAgentFsBranchesQuery,
    ) -> ServerResult<ListAgentFsBranchesResponse>;
    fn get_branch(&self, id: &str) -> ServerResult<AgentFsBranchInfo>;
    fn delete_branch(&self, id: &str) -> ServerResult<DeleteAgentFsBranchResponse>;
    fn diff_branch(&self, id: &str) -> ServerResult<AgentFsBranchDiffResponse>;
    fn read_branch_file(&self, id: &str, path: &str) -> ServerResult<AgentFsFileContent>;
    fn read_blob(&self, algorithm: &str, hash: &str) -> ServerResult<AgentFsBlobContent>;
    fn branch_manifest(
        &self,
        id: &str,
        query: &AgentFsManifestQuery,
    ) -> ServerResult<AgentFsManifestResponse>;
    fn snapshot_manifest(
        &self,
        id: &str,
        query: &AgentFsManifestQuery,
    ) -> ServerResult<AgentFsManifestResponse>;
    fn branch_status(&self, id: &str) -> ServerResult<AgentFsBranchStatusResponse>;
}

/// AgentFS-backed implementation for task-management snapshots.
pub struct AgentFsSnapshotService {
    storage_root: PathBuf,
    cas: DiskBlobStore,
    state: Mutex<SnapshotServiceState>,
}

#[derive(Default)]
struct SnapshotServiceState {
    workspaces: HashMap<PathBuf, WorkspaceGraph>,
    records: HashMap<String, SnapshotRecord>,
    content_index: HashMap<String, Vec<String>>,
    branches: HashMap<String, BranchRecord>,
}

struct WorkspaceGraph {
    core: FsCore,
    _backstore_dir: tempfile::TempDir,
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
    created_at_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BranchRecord {
    local_id: String,
    workspace_key: PathBuf,
    workspace_path: String,
    session_id: Option<String>,
    name: Option<String>,
    base_snapshot_id: String,
    head_snapshot_id: String,
    created_at_unix_ms: u64,
    updated_at_unix_ms: u64,
}

struct PersistedSnapshotHash {
    content_id: String,
    algorithm: String,
    root_hash: String,
    size_bytes: u64,
}

impl AgentFsSnapshotService {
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
                .expect("fallback AgentFS CAS store"),
                state: Mutex::new(SnapshotServiceState::default()),
            }
        })
    }

    pub fn for_config(config: &ServerConfig) -> ServerResult<Self> {
        Self::new_with_storage_root(Self::storage_root_for_config(config)?)
    }

    pub fn new_with_storage_root(storage_root: PathBuf) -> ServerResult<Self> {
        let state = SnapshotServiceState::load(&storage_root)?;
        let cas = DiskBlobStore::new(storage_root.join("cas"))
            .map_err(|err| ServerError::Internal(format!("failed to initialize CAS: {err}")))?;
        Ok(Self {
            storage_root,
            cas,
            state: Mutex::new(state),
        })
    }

    fn ensure_workspace_graph<'a>(
        state: &'a mut SnapshotServiceState,
        workspace_key: &Path,
    ) -> ServerResult<&'a mut WorkspaceGraph> {
        if !state.workspaces.contains_key(workspace_key) {
            state.workspaces.insert(
                workspace_key.to_path_buf(),
                WorkspaceGraph::new(workspace_key)?,
            );
        }

        state
            .workspaces
            .get_mut(workspace_key)
            .ok_or_else(|| ServerError::Internal("AgentFS workspace graph missing".to_string()))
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
        request: &CreateAgentFsSnapshot,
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
            created_at_unix_ms: metadata.created_at_unix_ms,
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

    fn to_branch_reference(record: &BranchRecord) -> AgentFsBranchReference {
        AgentFsBranchReference {
            kind: "branch".to_string(),
            id: record.local_id.clone(),
        }
    }

    fn to_branch_contract(
        state: &SnapshotServiceState,
        record: &BranchRecord,
    ) -> ServerResult<AgentFsBranchInfo> {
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

        Ok(AgentFsBranchInfo {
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
            "failed to allocate unique AgentFS branch id".to_string(),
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
        query: &AgentFsManifestQuery,
    ) -> ServerResult<AgentFsManifestResponse> {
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

        Ok(AgentFsManifestResponse {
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

    fn storage_root_for_config(config: &ServerConfig) -> ServerResult<PathBuf> {
        if let Some(recordings_dir) = &config.recordings_dir {
            return Ok(recordings_dir.join("agentfs-snapshots"));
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
        Ok(parent.join(format!("{file_name}.agentfs-snapshots")))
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

impl Default for AgentFsSnapshotService {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceGraph {
    fn new(workspace_path: &Path) -> ServerResult<Self> {
        let backstore_dir = tempfile::tempdir().map_err(|err| {
            ServerError::Internal(format!("failed to create AgentFS backstore: {}", err))
        })?;
        let config = FsConfig {
            backstore: BackstoreMode::HostFs {
                root: backstore_dir.path().to_path_buf(),
                prefer_native_snapshots: false,
            },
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
            _backstore_dir: backstore_dir,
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

impl AgentFsSnapshotManager for AgentFsSnapshotService {
    fn create_snapshot(&self, request: CreateAgentFsSnapshot) -> ServerResult<SnapshotMetadata> {
        let workspace_key = Self::canonical_workspace_path(&request.workspace_path)?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let graph = Self::ensure_workspace_graph(&mut state, &workspace_key)?;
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

        if let Some(graph) = state.workspaces.get_mut(&record.workspace_key) {
            graph.core.snapshot_delete(snapshot_id).map_err(map_fs_error)?;
        }

        remove_file_if_exists(self.record_path(&record.local_id))?;
        remove_dir_all_if_exists(self.content_path(&record.local_id))?;
        state.records.remove(&local_id);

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

    fn read_snapshot_file(&self, id: &str, path: &str) -> ServerResult<AgentFsFileContent> {
        let relative_path = safe_agentfs_snapshot_relative_path(path)?;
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

        Ok(AgentFsFileContent {
            path: relative_path.to_string_lossy().replace('\\', "/"),
            snapshot_id: local_id,
            size_bytes: metadata.len(),
            bytes,
            content_type,
            binary,
        })
    }

    fn create_branch(&self, request: CreateAgentFsBranch) -> ServerResult<AgentFsBranchInfo> {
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
        query: &ListAgentFsBranchesQuery,
    ) -> ServerResult<ListAgentFsBranchesResponse> {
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

        Ok(ListAgentFsBranchesResponse { branches })
    }

    fn get_branch(&self, id: &str) -> ServerResult<AgentFsBranchInfo> {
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

    fn delete_branch(&self, id: &str) -> ServerResult<DeleteAgentFsBranchResponse> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
        let record = state
            .branches
            .remove(id)
            .ok_or_else(|| ServerError::NotFound(format!("branch '{}' not found", id)))?;
        remove_file_if_exists(self.branch_path(&record.local_id))?;
        Ok(DeleteAgentFsBranchResponse {
            id: record.local_id,
            deleted: true,
        })
    }

    fn diff_branch(&self, id: &str) -> ServerResult<AgentFsBranchDiffResponse> {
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

        Ok(AgentFsBranchDiffResponse {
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

    fn read_branch_file(&self, id: &str, path: &str) -> ServerResult<AgentFsFileContent> {
        let _ = safe_agentfs_snapshot_relative_path(path)?;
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

    fn read_blob(&self, algorithm: &str, hash: &str) -> ServerResult<AgentFsBlobContent> {
        if algorithm != "b3" {
            return Err(ServerError::BadRequest(format!(
                "unsupported AgentFS blob algorithm '{algorithm}'"
            )));
        }
        let bytes = self.cas.read_blob(hash).map_err(|err| map_cas_read_error(err, hash))?;
        Ok(AgentFsBlobContent {
            algorithm: algorithm.to_string(),
            hash: hash.to_string(),
            bytes,
        })
    }

    fn branch_manifest(
        &self,
        id: &str,
        query: &AgentFsManifestQuery,
    ) -> ServerResult<AgentFsManifestResponse> {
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
        query: &AgentFsManifestQuery,
    ) -> ServerResult<AgentFsManifestResponse> {
        let local_id = {
            let state = self
                .state
                .lock()
                .map_err(|_| ServerError::Internal("snapshot service lock poisoned".to_string()))?;
            Self::resolve_local_id_locked(&state, id)?
        };
        self.manifest_for_snapshot_id("snapshot", id, &local_id, query)
    }

    fn branch_status(&self, id: &str) -> ServerResult<AgentFsBranchStatusResponse> {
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
        let query = AgentFsManifestQuery::default();
        let manifest =
            self.manifest_for_snapshot_id("branch", id, &branch.head_snapshot_id, &query)?;
        let files = manifest
            .entries
            .iter()
            .filter(|entry| entry.kind == AgentFsManifestEntryKind::File)
            .count();
        let bytes_total = manifest
            .entries
            .iter()
            .filter(|entry| entry.kind != AgentFsManifestEntryKind::Directory)
            .map(|entry| entry.size)
            .sum();
        let blobs_total = manifest
            .entries
            .iter()
            .filter(|entry| entry.kind != AgentFsManifestEntryKind::Directory)
            .count();

        Ok(AgentFsBranchStatusResponse {
            branch_id: branch.local_id,
            head_snapshot_id: branch.head_snapshot_id,
            source: "local".to_string(),
            materialization: AgentFsMaterializationStatus {
                state: "complete".to_string(),
                files_total: files,
                files_materialized: files,
                bytes_total,
                bytes_materialized: bytes_total,
            },
            fetch: AgentFsFetchStatus {
                state: "complete".to_string(),
                blobs_total,
                blobs_fetched: blobs_total,
                bytes_total,
                bytes_fetched: bytes_total,
                missing_blobs: Vec::new(),
            },
        })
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
        .output()
        .map_err(|err| ServerError::Internal(format!("failed to execute git diff: {}", err)))?;

    if output.status.success() || output.status.code() == Some(1) {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(ServerError::Internal(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )))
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
        .output()
        .map_err(|err| ServerError::Internal(format!("failed to execute git diff: {}", err)))?;

    if !(output.status.success() || output.status.code() == Some(1)) {
        return Err(ServerError::Internal(format!(
            "git diff --name-status failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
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
        .output()
        .map_err(|err| ServerError::Internal(format!("failed to execute git diff: {}", err)))?;

    if !(output.status.success() || output.status.code() == Some(1)) {
        return Err(ServerError::Internal(format!(
            "git diff --numstat failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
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
    let identifier = AgentFsSnapshotIdentifier::blake3(root_hash.clone(), size_bytes)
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
struct CanonicalAgentFsManifest<'a> {
    version: u32,
    snapshot_id: &'a str,
    algorithm: &'a str,
    entries: &'a [AgentFsManifestEntry],
}

fn canonical_manifest_hash(
    snapshot_id: &str,
    entries: &[AgentFsManifestEntry],
) -> ServerResult<String> {
    let bytes = serde_json::to_vec(&CanonicalAgentFsManifest {
        version: 1,
        snapshot_id,
        algorithm: "b3",
        entries,
    })
    .map_err(|err| ServerError::Internal(format!("failed to encode AgentFS manifest: {err}")))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

fn collect_manifest_entries(
    cas: &DiskBlobStore,
    root: &Path,
) -> ServerResult<Vec<AgentFsManifestEntry>> {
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
    entries: &mut Vec<AgentFsManifestEntry>,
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
            (AgentFsManifestEntryKind::Symlink, write.hash, write.size)
        } else if metadata.is_file() {
            let bytes = fs::read(&path).map_err(|err| {
                ServerError::Internal(format!(
                    "failed to read snapshot manifest file '{}': {err}",
                    path.display()
                ))
            })?;
            let write = cas.write_blob(&bytes, BlobOrigin::Local).map_err(map_cas_write_error)?;
            (AgentFsManifestEntryKind::File, write.hash, write.size)
        } else if metadata.is_dir() {
            (
                AgentFsManifestEntryKind::Directory,
                blake3::hash(b"ah.cas.dir-data.v1").to_hex().to_string(),
                0,
            )
        } else {
            return Err(ServerError::Internal(format!(
                "snapshot manifest path '{}' has unsupported file type",
                path.display()
            )));
        };

        entries.push(AgentFsManifestEntry {
            path: manifest_path,
            kind: kind.clone(),
            hash,
            size,
            mode: manifest_mode(&metadata),
            uid: manifest_uid(&metadata),
            gid: manifest_gid(&metadata),
            mtime_nanos: manifest_mtime_nanos(&metadata),
        });

        if kind == AgentFsManifestEntryKind::Directory {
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

fn map_cas_write_error(err: CasError) -> ServerError {
    ServerError::Internal(format!("failed to write AgentFS CAS blob: {err}"))
}

fn map_cas_read_error(err: CasError, hash: &str) -> ServerError {
    match err {
        CasError::InvalidHash(_) => {
            ServerError::BadRequest(format!("invalid AgentFS b3 blob hash '{hash}'"))
        }
        CasError::MissingBlob(_) => {
            ServerError::NotFound(format!("AgentFS blob '{hash}' not found"))
        }
        CasError::Io { source, .. } if source.kind() == io::ErrorKind::NotFound => {
            ServerError::NotFound(format!("AgentFS blob '{hash}' not found"))
        }
        CasError::HashMismatch { expected, actual } => ServerError::Internal(format!(
            "AgentFS blob '{expected}' failed verification: computed {actual}"
        )),
        err => ServerError::Internal(format!("failed to read AgentFS CAS blob '{hash}': {err}")),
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

pub(crate) fn safe_agentfs_snapshot_relative_path(path: &str) -> ServerResult<PathBuf> {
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
            ServerError::BadRequest("invalid AgentFS snapshot request".to_string())
        }
        FsError::Busy => ServerError::BadRequest("snapshot is still in use".to_string()),
        other => ServerError::Internal(format!("AgentFS snapshot error: {}", other)),
    }
}
