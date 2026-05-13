// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS-backed task-management snapshot service.

use crate::{
    config::ServerConfig,
    error::{ServerError, ServerResult},
};
use agentfs_core::{
    AgentFsSnapshotIdentifier, AgentFsSnapshotMetadata as CoreSnapshotMetadata, FsConfig, FsCore,
    FsError, MaterializationMode, SnapshotId,
    config::{BackstoreMode, OverlayConfig},
};
use ah_rest_api_contract::{
    DeleteSnapshotResponse, ListSnapshotsQuery, ListSnapshotsResponse, SnapshotDiffResponse,
    SnapshotMetadata, SnapshotReference,
};
use chrono::{TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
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

/// Production abstraction used by REST handlers.
pub trait AgentFsSnapshotManager: Send + Sync {
    fn create_snapshot(&self, request: CreateAgentFsSnapshot) -> ServerResult<SnapshotMetadata>;
    fn list_snapshots(&self, query: &ListSnapshotsQuery) -> ServerResult<ListSnapshotsResponse>;
    fn get_snapshot(&self, id: &str) -> ServerResult<SnapshotMetadata>;
    fn delete_snapshot(&self, id: &str) -> ServerResult<DeleteSnapshotResponse>;
    fn diff_snapshots(&self, id: &str, against: &str) -> ServerResult<SnapshotDiffResponse>;
}

/// AgentFS-backed implementation for task-management snapshots.
pub struct AgentFsSnapshotService {
    storage_root: PathBuf,
    state: Mutex<SnapshotServiceState>,
}

#[derive(Default)]
struct SnapshotServiceState {
    workspaces: HashMap<PathBuf, WorkspaceGraph>,
    records: HashMap<String, SnapshotRecord>,
    content_index: HashMap<String, Vec<String>>,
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
                state: Mutex::new(SnapshotServiceState::default()),
            }
        })
    }

    pub fn for_config(config: &ServerConfig) -> ServerResult<Self> {
        Self::new_with_storage_root(Self::storage_root_for_config(config)?)
    }

    pub fn new_with_storage_root(storage_root: PathBuf) -> ServerResult<Self> {
        let state = SnapshotServiceState::load(&storage_root)?;
        Ok(Self {
            storage_root,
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
        let (files_changed, lines_added, lines_removed) = git_numstat(&from_dir, &to_dir)?;

        Ok(SnapshotDiffResponse {
            from: Self::to_reference(&from_record),
            to: Self::to_reference(&to_record),
            diff: normalize_no_index_diff(&diff),
            stat: normalize_no_index_diff(&stat),
            files_changed,
            lines_added,
            lines_removed,
        })
    }
}

fn git_diff(from_dir: &Path, to_dir: &Path, stat: bool) -> ServerResult<String> {
    let (working_dir, from_name, to_name) = no_index_paths(from_dir, to_dir)?;
    let mut command = Command::new("git");
    command.current_dir(working_dir);
    command.arg("diff").arg("--no-index");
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

fn git_numstat(from_dir: &Path, to_dir: &Path) -> ServerResult<(usize, usize, usize)> {
    let (working_dir, from_name, to_name) = no_index_paths(from_dir, to_dir)?;
    let output = Command::new("git")
        .current_dir(working_dir)
        .arg("diff")
        .arg("--no-index")
        .arg("--numstat")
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

    let mut files_changed = 0usize;
    let mut lines_added = 0usize;
    let mut lines_removed = 0usize;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut parts = line.split('\t');
        let added = parts.next().unwrap_or_default();
        let removed = parts.next().unwrap_or_default();
        files_changed += 1;
        lines_added += added.parse::<usize>().unwrap_or(0);
        lines_removed += removed.parse::<usize>().unwrap_or(0);
    }

    Ok((files_changed, lines_added, lines_removed))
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
        for marker in ["--- ", "+++ "] {
            if let Some(path) = line.strip_prefix(marker) {
                return format!("{marker}{}", normalize_no_index_path(path));
            }
        }
    }

    if let Some((path, rest)) = line.split_once('|') {
        let trimmed = path.trim_start();
        if trimmed.starts_with("from/") || trimmed.starts_with("to/") {
            let leading = &path[..path.len() - trimmed.len()];
            return format!("{leading}{}|{rest}", normalize_no_index_path(trimmed));
        }
    }

    line.to_string()
}

fn normalize_no_index_path(path: &str) -> String {
    path.strip_prefix("a/from/")
        .map(|rest| format!("a/{rest}"))
        .or_else(|| path.strip_prefix("b/to/").map(|rest| format!("b/{rest}")))
        .or_else(|| path.strip_prefix("from/").map(str::to_string))
        .or_else(|| path.strip_prefix("to/").map(str::to_string))
        .unwrap_or_else(|| path.to_string())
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
