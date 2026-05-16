// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Editor-support REST extensions for branch change manifests and dirty-buffer stash.

use crate::editor_retarget::{
    LinuxRetargetPlan, RetargetAttempt, attempt_linux_retarget, attempt_windows_retarget,
    derive_branch_source_path, derive_windows_retarget_plan, linux_retarget_enabled,
    target_mount_path, windows_retarget_enabled,
};
use crate::error::{ServerError, ServerResult};
use crate::handlers::file_content::raw_file_response;
use crate::state::AppState;
use ah_local_db::{SessionStore as DbSessionStore, TaskId, TaskStore, TenantContext};
use ah_rest_api_contract::{
    AgentFsBranchInfo, EditorChangeKind, EditorChangeManifestEntry, EditorStashQuery,
    EditorStashResponse, EditorWindowFocusResponse, EditorWindowListResponse, FilterQuery,
    ListAgentFsBranchesQuery, RegisterEditorWindowRequest, SandboxDiffQuery,
    SandboxRetargetRequest, SandboxRetargetResponse, SandboxRetargetStatus, Session,
    SnapshotDiffFileStat,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    response::sse::{Event, KeepAlive, Sse},
};
use futures::{Stream, StreamExt};
use std::{
    collections::{BTreeSet, HashSet},
    convert::Infallible,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    pin::Pin,
    time::Duration,
};
use tokio_stream::wrappers::BroadcastStream;
use uuid::Uuid;

const MANIFEST_ONLY_MESSAGE: &str = "Change manifest computed; OS-level editor retarget is not implemented in this build and remains probe-gated.";

type EditorWindowSseStream = Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

/// List editor windows registered with the daemon focus broker.
pub async fn list_editor_windows(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
) -> ServerResult<Json<EditorWindowListResponse>> {
    Ok(Json(EditorWindowListResponse {
        windows: state.editor_windows.list(tenant_ctx.tenant_id().as_str()).await,
    }))
}

/// Register or refresh the current editor window's rooted branch path.
pub async fn register_editor_window(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<RegisterEditorWindowRequest>,
) -> ServerResult<(StatusCode, Json<ah_rest_api_contract::EditorWindowInfo>)> {
    let info = state
        .editor_windows
        .register(
            tenant_ctx.tenant_id().as_str(),
            &id,
            &request.root_branch_path,
            &request.editor,
            request.label,
        )
        .await
        .map_err(ServerError::BadRequest)?;

    Ok((StatusCode::OK, Json(info)))
}

/// Publish a focus request to a registered editor window.
pub async fn focus_editor_window(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ServerResult<Json<EditorWindowFocusResponse>> {
    let Some((_event, delivered)) =
        state.editor_windows.request_focus(tenant_ctx.tenant_id().as_str(), &id).await
    else {
        return Err(ServerError::NotFound(format!(
            "editor window '{}' is not registered",
            id
        )));
    };

    Ok(Json(EditorWindowFocusResponse {
        target_window_id: id,
        delivered,
    }))
}

/// Stream focus requests for a registered editor window.
pub async fn stream_editor_window_events(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ServerResult<Sse<EditorWindowSseStream>> {
    let Some(receiver) = state.editor_windows.subscribe(tenant_ctx.tenant_id().as_str(), &id).await
    else {
        return Err(ServerError::NotFound(format!(
            "editor window '{}' is not registered",
            id
        )));
    };

    let stream = BroadcastStream::new(receiver).filter_map(|result| async move {
        match result {
            Ok(event) => {
                let payload = serde_json::to_string(&event).unwrap_or_else(|_| "{}".to_string());
                Some(Ok(Event::default()
                    .event("editor-window-focus")
                    .data(payload)))
            }
            Err(_) => None,
        }
    });

    Ok(Sse::new(Box::pin(stream) as EditorWindowSseStream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive")))
}

#[derive(Debug, Clone)]
struct EditorScope {
    task_id: String,
    workspace_path: Option<PathBuf>,
    session_ids: Vec<String>,
    branch_ids: Vec<String>,
}

/// Compute the editor change manifest between two AgentFS branches without retargeting.
pub async fn sandbox_diff(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<SandboxDiffQuery>,
) -> ServerResult<Json<SandboxRetargetResponse>> {
    resolve_editor_scope(&tenant_ctx, &state, &id).await?;

    Ok(Json(branch_change_manifest(
        &state,
        &query.from,
        &query.to,
        false,
        SandboxRetargetStatus::NotRequested,
        None,
    )?))
}

/// Compute the editor change manifest from the caller's branch to the latest task/session branch.
///
/// By default this remains M3-compatible manifest-only behavior. Linux live
/// retarget is explicitly gated by `AH_ENABLE_LINUX_SANDBOX_RETARGET=1` and
/// reports a blocked status instead of pretending success when preflight fails.
pub async fn sandbox_retarget(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<SandboxRetargetRequest>,
) -> ServerResult<Json<SandboxRetargetResponse>> {
    if request.editor_pid == 0 {
        return Err(ServerError::BadRequest(
            "editor_pid must be a positive OS process identifier".to_string(),
        ));
    }

    let scope = resolve_editor_scope(&tenant_ctx, &state, &id).await?;
    let target = latest_branch_for_scope(&state, &scope)?;
    let (retargeted, retarget_status, retarget_message) = if windows_retarget_enabled() {
        match derive_windows_retarget_plan(request.editor_pid, &target.id) {
            Ok(plan) => match attempt_windows_retarget(&plan) {
                RetargetAttempt::Retargeted(message) => {
                    (true, SandboxRetargetStatus::Retargeted, Some(message))
                }
                RetargetAttempt::Blocked(message) => {
                    (false, SandboxRetargetStatus::Blocked, Some(message))
                }
            },
            Err(message) => (false, SandboxRetargetStatus::Blocked, Some(message)),
        }
    } else if linux_retarget_enabled() {
        let source_path = derive_branch_source_path(
            scope.workspace_path.as_deref(),
            &request.current_branch_id,
            &target.id,
        );
        let target_path = target_mount_path(scope.workspace_path.as_deref());
        match (source_path, target_path) {
            (Some(source_path), Some(target_path)) => {
                match attempt_linux_retarget(&LinuxRetargetPlan {
                    editor_pid: request.editor_pid,
                    source_path,
                    target_path,
                }) {
                    RetargetAttempt::Retargeted(message) => {
                        (true, SandboxRetargetStatus::Retargeted, Some(message))
                    }
                    RetargetAttempt::Blocked(message) => {
                        (false, SandboxRetargetStatus::Blocked, Some(message))
                    }
                }
            }
            _ => (
                false,
                SandboxRetargetStatus::Blocked,
                Some(format!(
                    "blocked: could not derive Linux retarget source/target paths for task/session '{}' from workspace {:?}, current branch '{}', and target branch '{}'; set AH_LINUX_SANDBOX_RETARGET_SOURCE_PATH and AH_LINUX_SANDBOX_RETARGET_TARGET_PATH for the privileged prototype",
                    scope.task_id, scope.workspace_path, request.current_branch_id, target.id
                )),
            ),
        }
    } else {
        (
            false,
            SandboxRetargetStatus::ManifestOnly,
            Some(MANIFEST_ONLY_MESSAGE.to_string()),
        )
    };

    Ok(Json(branch_change_manifest(
        &state,
        &request.current_branch_id,
        &target.id,
        retargeted,
        retarget_status,
        retarget_message,
    )?))
}

/// Store raw dirty-buffer bytes in the task-scoped editor stash.
pub async fn stash_buffer(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<EditorStashQuery>,
    body: Bytes,
) -> ServerResult<(StatusCode, Json<EditorStashResponse>)> {
    if query.editor_pid == 0 {
        return Err(ServerError::BadRequest(
            "editor_pid must be a positive OS process identifier".to_string(),
        ));
    }

    let scope = resolve_editor_scope(&tenant_ctx, &state, &id).await?;
    let workspace = scope.workspace_path.as_ref().ok_or_else(|| {
        ServerError::BadRequest(format!(
            "task/session '{}' does not have a workspace path for editor stash storage",
            id
        ))
    })?;
    let basename = sanitize_stash_basename(&query.path);
    let parent = stash_directory(workspace, &scope.task_id, &basename, true)?;
    let target = stash_file_path(&parent, query.editor_pid);

    let temporary = parent.join(format!(".{}.tmp", Uuid::new_v4()));
    let mut temporary_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|err| {
            ServerError::Internal(format!(
                "failed to create editor stash file '{}': {err}",
                temporary.display()
            ))
        })?;
    temporary_file.write_all(&body).map_err(|err| {
        let _ = fs::remove_file(&temporary);
        ServerError::Internal(format!(
            "failed to write editor stash file '{}': {err}",
            temporary.display()
        ))
    })?;
    temporary_file.flush().map_err(|err| {
        let _ = fs::remove_file(&temporary);
        ServerError::Internal(format!(
            "failed to flush editor stash file '{}': {err}",
            temporary.display()
        ))
    })?;
    drop(temporary_file);
    fs::rename(&temporary, &target).map_err(|err| {
        let _ = fs::remove_file(&temporary);
        ServerError::Internal(format!(
            "failed to publish editor stash file '{}': {err}",
            target.display()
        ))
    })?;

    Ok((
        StatusCode::CREATED,
        Json(EditorStashResponse {
            task_id: scope.task_id,
            editor_pid: query.editor_pid,
            basename,
            size_bytes: body.len() as u64,
            stored: true,
        }),
    ))
}

/// Retrieve raw dirty-buffer bytes previously stored by `stash_buffer`.
pub async fn get_stash_buffer(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<EditorStashQuery>,
) -> ServerResult<Response> {
    if query.editor_pid == 0 {
        return Err(ServerError::BadRequest(
            "editor_pid must be a positive OS process identifier".to_string(),
        ));
    }

    let scope = resolve_editor_scope(&tenant_ctx, &state, &id).await?;
    let workspace = scope.workspace_path.as_ref().ok_or_else(|| {
        ServerError::BadRequest(format!(
            "task/session '{}' does not have a workspace path for editor stash storage",
            id
        ))
    })?;
    let basename = sanitize_stash_basename(&query.path);
    let parent = stash_directory(workspace, &scope.task_id, &basename, false)?;
    let target = stash_file_path(&parent, query.editor_pid);
    let bytes = read_stash_file(&target, &basename, query.editor_pid)?;
    let total_size_bytes = bytes.len() as u64;

    raw_file_response(
        &headers,
        bytes,
        "application/octet-stream",
        total_size_bytes,
        &[
            ("x-ah-task-id", scope.task_id),
            ("x-ah-editor-pid", query.editor_pid.to_string()),
            ("x-ah-stash-basename", basename),
        ],
    )
}

async fn resolve_editor_scope(
    tenant_ctx: &TenantContext,
    state: &AppState,
    id: &str,
) -> ServerResult<EditorScope> {
    let task_store = TaskStore::new(state.db.pool(), tenant_ctx);
    if let Some(task) = task_store.get(&TaskId::from_string(id)).await? {
        let sessions = state
            .session_store
            .list_sessions(&FilterQuery {
                status: None,
                agent: None,
                project_id: None,
                tenant_id: None,
                task_id: Some(id.to_string()),
            })
            .await
            .map_err(|err| ServerError::Internal(format!("failed to list task sessions: {err}")))?;
        let workspace_path = task
            .workspace_path
            .filter(|path| !path.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| first_session_workspace(&sessions));
        let branch_ids = sessions
            .iter()
            .filter_map(|session| session.agentfs_branch_id.clone())
            .collect();

        return Ok(EditorScope {
            task_id: id.to_string(),
            workspace_path,
            session_ids: sessions.into_iter().map(|session| session.id).collect(),
            branch_ids,
        });
    }

    let internal_session = state.session_store.get_session(id).await?;
    let db_session_store = DbSessionStore::new(state.db.pool(), tenant_ctx);
    let db_session = db_session_store.get(id).await?;

    if let Some(internal_session) = internal_session {
        let task_id = db_session
            .as_ref()
            .and_then(|record| record.task_id.clone())
            .unwrap_or_else(|| id.to_string());
        let workspace_path = db_session
            .as_ref()
            .and_then(|record| record.workspace_path.clone())
            .filter(|path| !path.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| session_workspace(&internal_session.session));

        return Ok(EditorScope {
            task_id,
            workspace_path,
            session_ids: vec![id.to_string()],
            branch_ids: internal_session.session.agentfs_branch_id.into_iter().collect(),
        });
    }

    if let Some(record) = db_session {
        return Ok(EditorScope {
            task_id: record.task_id.unwrap_or_else(|| id.to_string()),
            workspace_path: record
                .workspace_path
                .filter(|path| !path.trim().is_empty())
                .map(PathBuf::from),
            session_ids: vec![record.id],
            branch_ids: record.agentfs_branch_id.into_iter().collect(),
        });
    }

    Err(ServerError::NotFound(format!(
        "task/session '{}' not found",
        id
    )))
}

fn first_session_workspace(sessions: &[Session]) -> Option<PathBuf> {
    sessions.iter().find_map(session_workspace)
}

fn session_workspace(session: &Session) -> Option<PathBuf> {
    (!session.workspace.mount_path.trim().is_empty())
        .then(|| PathBuf::from(&session.workspace.mount_path))
}

fn latest_branch_for_scope(
    state: &AppState,
    scope: &EditorScope,
) -> ServerResult<AgentFsBranchInfo> {
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();

    for branch_id in &scope.branch_ids {
        if seen.insert(branch_id.clone()) {
            candidates.push(state.agentfs_snapshots.get_branch(branch_id)?);
        }
    }

    for session_id in &scope.session_ids {
        let branches = state
            .agentfs_snapshots
            .list_branches(&ListAgentFsBranchesQuery {
                workspace_path: None,
                session_id: Some(session_id.clone()),
            })?
            .branches;
        for branch in branches {
            if seen.insert(branch.id.clone()) {
                candidates.push(branch);
            }
        }
    }

    candidates
        .into_iter()
        .max_by(|left, right| {
            left.updated_at
                .cmp(&right.updated_at)
                .then_with(|| left.created_at.cmp(&right.created_at))
                .then_with(|| left.id.cmp(&right.id))
        })
        .ok_or_else(|| {
            ServerError::NotFound(format!(
                "task/session '{}' has no AgentFS branch to retarget to",
                scope.task_id
            ))
        })
}

fn branch_change_manifest(
    state: &AppState,
    from_branch_id: &str,
    to_branch_id: &str,
    retargeted: bool,
    retarget_status: SandboxRetargetStatus,
    retarget_message: Option<String>,
) -> ServerResult<SandboxRetargetResponse> {
    let from_branch = state.agentfs_snapshots.get_branch(from_branch_id)?;
    let to_branch = state.agentfs_snapshots.get_branch(to_branch_id)?;
    let diff = state
        .agentfs_snapshots
        .diff_snapshots(&to_branch.head_snapshot.id, &from_branch.head_snapshot.id)?;

    Ok(SandboxRetargetResponse {
        from_branch: from_branch.id,
        to_branch: to_branch.id,
        retargeted,
        retarget_status,
        retarget_message,
        changes: manifest_from_file_stats(&diff.files),
    })
}

fn manifest_from_file_stats(files: &[SnapshotDiffFileStat]) -> Vec<EditorChangeManifestEntry> {
    let mut entries = BTreeSet::new();
    for file in files {
        match file.status.as_str() {
            "added" => push_manifest_entry(&mut entries, &file.path, EditorChangeKind::Added),
            "deleted" => push_manifest_entry(&mut entries, &file.path, EditorChangeKind::Deleted),
            "modified" => push_manifest_entry(&mut entries, &file.path, EditorChangeKind::Modified),
            "typeChanged" | "typechanged" => {
                push_manifest_entry(&mut entries, &file.path, EditorChangeKind::TreeReplaced)
            }
            "renamed" => {
                if let Some(old_path) = file.old_path.as_deref() {
                    push_manifest_entry(&mut entries, old_path, EditorChangeKind::Deleted);
                    push_manifest_entry(&mut entries, &file.path, EditorChangeKind::Added);
                } else {
                    push_manifest_entry(&mut entries, &file.path, EditorChangeKind::Modified);
                }
            }
            _ => push_manifest_entry(&mut entries, &file.path, EditorChangeKind::Modified),
        }
    }

    entries
        .into_iter()
        .map(|(path, kind)| EditorChangeManifestEntry { path, kind })
        .collect()
}

fn push_manifest_entry(
    entries: &mut BTreeSet<(String, EditorChangeKind)>,
    path: &str,
    kind: EditorChangeKind,
) {
    if !path.is_empty() {
        entries.insert((path.to_string(), kind));
    }
}

fn stash_directory(
    workspace: &Path,
    task_id: &str,
    basename: &str,
    create: bool,
) -> ServerResult<PathBuf> {
    let mut dir = dunce::canonicalize(workspace).map_err(|err| {
        ServerError::BadRequest(format!(
            "workspace path '{}' could not be canonicalized for editor stash storage: {err}",
            workspace.display()
        ))
    })?;

    let task_component = sanitize_stash_component(task_id);
    let components = [".ah", "stash", task_component.as_str(), basename];
    let mut missing_parent = false;
    for component in components {
        let next = dir.join(component);
        if missing_parent {
            dir = next;
            continue;
        }

        match fs::symlink_metadata(&next) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(ServerError::BadRequest(format!(
                        "editor stash path component '{}' must not be a symlink",
                        next.display()
                    )));
                }
                if !metadata.is_dir() {
                    return Err(ServerError::BadRequest(format!(
                        "editor stash path component '{}' must be a directory",
                        next.display()
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if create {
                    fs::create_dir(&next).map_err(|err| {
                        ServerError::Internal(format!(
                            "failed to create editor stash directory '{}': {err}",
                            next.display()
                        ))
                    })?;
                } else {
                    missing_parent = true;
                }
            }
            Err(err) => {
                return Err(ServerError::Internal(format!(
                    "failed to inspect editor stash path component '{}': {err}",
                    next.display()
                )));
            }
        }

        dir = next;
    }

    Ok(dir)
}

fn stash_file_path(parent: &Path, editor_pid: u32) -> PathBuf {
    parent.join(format!("{editor_pid}.buf"))
}

fn read_stash_file(target: &Path, basename: &str, editor_pid: u32) -> ServerResult<Vec<u8>> {
    let metadata = fs::symlink_metadata(target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            ServerError::NotFound(format!(
                "editor stash '{}' for pid {} was not found",
                basename, editor_pid
            ))
        } else {
            ServerError::Internal(format!(
                "failed to inspect editor stash file '{}': {err}",
                target.display()
            ))
        }
    })?;
    if metadata.file_type().is_symlink() {
        return Err(ServerError::BadRequest(format!(
            "editor stash file '{}' must not be a symlink",
            target.display()
        )));
    }
    if !metadata.is_file() {
        return Err(ServerError::BadRequest(format!(
            "editor stash file '{}' must be a regular file",
            target.display()
        )));
    }

    fs::read(target).map_err(|err| {
        ServerError::Internal(format!(
            "failed to read editor stash file '{}': {err}",
            target.display()
        ))
    })
}

fn sanitize_stash_basename(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let raw = normalized
        .split('/')
        .rev()
        .find(|segment| !segment.trim().is_empty())
        .unwrap_or("buffer");
    sanitize_stash_component(raw)
}

fn sanitize_stash_component(component: &str) -> String {
    let mut sanitized = String::with_capacity(component.len().max(1));
    for ch in component.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            sanitized.push(ch);
        } else {
            sanitized.push('_');
        }
    }

    if sanitized.is_empty() || sanitized == "." || sanitized == ".." {
        "buffer".to_string()
    } else {
        sanitized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_conversion_uses_editor_change_kinds() {
        let files = vec![
            SnapshotDiffFileStat {
                path: "added.txt".to_string(),
                old_path: None,
                status: "added".to_string(),
                lines_added: 1,
                lines_removed: 0,
                binary: false,
            },
            SnapshotDiffFileStat {
                path: "deleted.txt".to_string(),
                old_path: None,
                status: "deleted".to_string(),
                lines_added: 0,
                lines_removed: 1,
                binary: false,
            },
            SnapshotDiffFileStat {
                path: "mode".to_string(),
                old_path: None,
                status: "typeChanged".to_string(),
                lines_added: 0,
                lines_removed: 0,
                binary: false,
            },
            SnapshotDiffFileStat {
                path: "modified.txt".to_string(),
                old_path: None,
                status: "modified".to_string(),
                lines_added: 1,
                lines_removed: 1,
                binary: false,
            },
            SnapshotDiffFileStat {
                path: "new.txt".to_string(),
                old_path: Some("old.txt".to_string()),
                status: "renamed".to_string(),
                lines_added: 0,
                lines_removed: 0,
                binary: false,
            },
        ];

        let manifest = manifest_from_file_stats(&files);
        assert_eq!(manifest.len(), 6);
        assert!(manifest.contains(&EditorChangeManifestEntry {
            path: "added.txt".to_string(),
            kind: EditorChangeKind::Added,
        }));
        assert!(manifest.contains(&EditorChangeManifestEntry {
            path: "deleted.txt".to_string(),
            kind: EditorChangeKind::Deleted,
        }));
        assert!(manifest.contains(&EditorChangeManifestEntry {
            path: "mode".to_string(),
            kind: EditorChangeKind::TreeReplaced,
        }));
        assert!(manifest.contains(&EditorChangeManifestEntry {
            path: "modified.txt".to_string(),
            kind: EditorChangeKind::Modified,
        }));
        assert!(manifest.contains(&EditorChangeManifestEntry {
            path: "old.txt".to_string(),
            kind: EditorChangeKind::Deleted,
        }));
        assert!(manifest.contains(&EditorChangeManifestEntry {
            path: "new.txt".to_string(),
            kind: EditorChangeKind::Added,
        }));
    }

    #[test]
    fn stash_basename_is_sanitized_to_one_component() {
        assert_eq!(
            sanitize_stash_basename("../tabs/dirty buffer.rs"),
            "dirty_buffer.rs"
        );
        assert_eq!(sanitize_stash_basename(r"C:\temp\dirty.bin"), "dirty.bin");
        assert_eq!(sanitize_stash_basename("../../.."), "buffer");
    }

    #[cfg(unix)]
    #[test]
    fn stash_directory_rejects_symlinked_components() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("workspace");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&workspace).expect("create workspace");
        fs::create_dir_all(&outside).expect("create outside dir");
        std::os::unix::fs::symlink(&outside, workspace.join(".ah")).expect("symlink .ah");

        let err = stash_directory(&workspace, "task-1", "dirty.rs", true)
            .expect_err("symlinked stash component must be rejected");
        assert!(
            matches!(err, ServerError::BadRequest(message) if message.contains("must not be a symlink"))
        );
        assert!(!outside.join("stash").exists());
    }
}
