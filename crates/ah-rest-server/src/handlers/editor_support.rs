// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Editor-support REST extensions for branch change manifests and dirty-buffer stash.

use crate::error::{ServerError, ServerResult};
use crate::handlers::agentharborfs::require_agentharborfs_branch_access;
use crate::handlers::file_content::raw_file_response;
use crate::state::AppState;
use ah_local_db::{SessionStore as DbSessionStore, TaskId, TaskStore, TenantContext};
use ah_rest_api_contract::{
    EditorChangeKind, EditorChangeManifestEntry, EditorStashQuery, EditorStashResponse,
    EditorWindowFocusResponse, EditorWindowListResponse, FilterQuery, RegisterEditorWindowRequest,
    SandboxDiffQuery, SandboxRetargetRequest, SandboxRetargetResponse, SandboxRetargetStatus,
    Session, SnapshotDiffFileStat,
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
    collections::BTreeSet,
    convert::Infallible,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    pin::Pin,
    time::Duration,
};
use tokio_stream::wrappers::BroadcastStream;
use uuid::Uuid;

const SANDBOX_RETARGET_GONE_MESSAGE: &str = "POST /api/v1/sessions/{id}/sandbox-retarget is retired. Use POST /api/v1/sessions/{id}/sandbox-diff for branch focus manifests and BranchFS provider mutation APIs for writable editor workflows.";

type EditorWindowSseStream = Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

/// List editor windows registered with the daemon focus broker.
pub async fn list_editor_windows(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
) -> ServerResult<Json<EditorWindowListResponse>> {
    Ok(Json(EditorWindowListResponse {
        windows: state.editor_windows.list(tenant_ctx.org_id().as_str()).await,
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
            tenant_ctx.org_id().as_str(),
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
        state.editor_windows.request_focus(tenant_ctx.org_id().as_str(), &id).await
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
    let Some(receiver) = state.editor_windows.subscribe(tenant_ctx.org_id().as_str(), &id).await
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
}

/// Compute the editor change manifest between two AgentHarborFS branches without retargeting.
pub async fn sandbox_diff(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<SandboxDiffQuery>,
) -> ServerResult<Json<SandboxRetargetResponse>> {
    resolve_editor_scope(&tenant_ctx, &state, &id).await?;
    require_agentharborfs_branch_access(&state, &tenant_ctx, &query.from)?;
    require_agentharborfs_branch_access(&state, &tenant_ctx, &query.to)?;

    Ok(Json(branch_change_manifest(
        &state,
        &query.from,
        &query.to,
        false,
        SandboxRetargetStatus::NotRequested,
        None,
    )?))
}

/// Return the retirement response for the historical OS-level editor retarget endpoint.
pub async fn sandbox_retarget(
    Extension(_tenant_ctx): Extension<TenantContext>,
    State(_state): State<AppState>,
    AxumPath(_id): AxumPath<String>,
    Json(_request): Json<SandboxRetargetRequest>,
) -> ServerResult<Json<SandboxRetargetResponse>> {
    Err(ServerError::Gone(SANDBOX_RETARGET_GONE_MESSAGE.to_string()))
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

    // The stash lives under the task's workspace `.ah/`. A hosted task's
    // workspace is on its executor, which stores it there.
    if crate::hosted_workspace::served_by_executors(&state) {
        let (task_id, workspace) = hosted_editor_workspace(&tenant_ctx, &state, &id).await?;
        let basename = sanitize_stash_basename(&query.path);
        workspace
            .write(
                &hosted_stash_path(&task_id, &basename, query.editor_pid),
                &body,
                false,
                None,
                ah_executor_control_proto::workspace::MAX_WORKSPACE_WRITE_BYTES,
            )
            .await?;
        return Ok((
            StatusCode::CREATED,
            Json(EditorStashResponse {
                task_id,
                editor_pid: query.editor_pid,
                basename,
                size_bytes: body.len() as u64,
                stored: true,
            }),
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

    // The stash lives under the task's workspace `.ah/`, which for a hosted
    // task is on its executor.
    let (task_id, basename, bytes) = if crate::hosted_workspace::served_by_executors(&state) {
        let (task_id, workspace) = hosted_editor_workspace(&tenant_ctx, &state, &id).await?;
        let basename = sanitize_stash_basename(&query.path);
        let bytes = workspace
            .read(
                ah_executor_control_proto::WorkspaceScope::TaskState,
                &hosted_stash_path(&task_id, &basename, query.editor_pid),
                ah_executor_control_proto::workspace::MAX_WORKSPACE_READ_BYTES,
            )
            .await?
            .ok_or_else(|| {
                ServerError::NotFound(format!(
                    "editor stash '{}' for pid {} was not found",
                    basename, query.editor_pid
                ))
            })?
            .bytes;
        (task_id, basename, bytes)
    } else {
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
        (scope.task_id, basename, bytes)
    };
    let total_size_bytes = bytes.len() as u64;

    raw_file_response(
        &headers,
        bytes,
        "application/octet-stream",
        total_size_bytes,
        &[
            ("x-ah-task-id", task_id),
            ("x-ah-editor-pid", query.editor_pid.to_string()),
            ("x-ah-stash-basename", basename),
        ],
    )
}

/// The stash file of `editor_pid`, relative to the task's workspace: the
/// path [`stash_directory`] and [`stash_file_path`] build locally.
fn hosted_stash_path(task_id: &str, basename: &str, editor_pid: u32) -> String {
    format!(
        ".ah/stash/{}/{basename}/{editor_pid}.buf",
        sanitize_stash_component(task_id)
    )
}

/// The task the editor stash of `id` belongs to, and the workspace it lives
/// in on that task's executor (a hosted deployment): `id` names a task, or a
/// session whose workspace is used.
async fn hosted_editor_workspace(
    tenant_ctx: &TenantContext,
    state: &AppState,
    id: &str,
) -> ServerResult<(String, crate::hosted_workspace::HostedWorkspace)> {
    let task_store = TaskStore::for_database(state.db.as_ref(), tenant_ctx);
    if let Some(task) = task_store.get(&TaskId::from_string(id)).await? {
        let workspace =
            crate::hosted_workspace::HostedWorkspace::for_task(state, tenant_ctx, &task).await?;
        return Ok((id.to_string(), workspace));
    }
    let db_session = DbSessionStore::for_database(state.db.as_ref(), tenant_ctx).get(id).await?;
    let Some(record) = db_session else {
        return Err(ServerError::NotFound(format!(
            "task/session '{}' not found",
            id
        )));
    };
    let workspace_path = record
        .workspace_path
        .clone()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| {
            ServerError::BadRequest(format!(
                "task/session '{}' does not have a workspace path for editor stash storage",
                id
            ))
        })?;
    let workspace = crate::hosted_workspace::HostedWorkspace::for_session(
        state,
        tenant_ctx,
        id,
        &workspace_path,
    )
    .await?;
    Ok((record.task_id.unwrap_or_else(|| id.to_string()), workspace))
}

async fn resolve_editor_scope(
    tenant_ctx: &TenantContext,
    state: &AppState,
    id: &str,
) -> ServerResult<EditorScope> {
    let task_store = TaskStore::for_database(state.db.as_ref(), tenant_ctx);
    if let Some(task) = task_store.get(&TaskId::from_string(id)).await? {
        let sessions = state
            .session_store
            .list_sessions_for_tenant(
                &FilterQuery {
                    status: None,
                    agent: None,
                    project_id: None,
                    org_id: None,
                    task_id: Some(id.to_string()),
                    ..FilterQuery::default()
                },
                tenant_ctx.org_id().as_ref(),
                false,
            )
            .await
            .map_err(|err| ServerError::Internal(format!("failed to list task sessions: {err}")))?;
        let workspace_path = task
            .workspace_path
            .filter(|path| !path.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| first_session_workspace(&sessions));

        return Ok(EditorScope {
            task_id: id.to_string(),
            workspace_path,
        });
    }

    let internal_session = state
        .session_store
        .get_session_for_tenant(id, tenant_ctx.org_id().as_ref(), false)
        .await?;
    let db_session_store = DbSessionStore::for_database(state.db.as_ref(), tenant_ctx);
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
        });
    }

    if let Some(record) = db_session {
        return Ok(EditorScope {
            task_id: record.task_id.unwrap_or_else(|| id.to_string()),
            workspace_path: record
                .workspace_path
                .filter(|path| !path.trim().is_empty())
                .map(PathBuf::from),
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
    let mount_path = crate::local_workspace::local_mount_path(session);
    (!mount_path.trim().is_empty()).then(|| PathBuf::from(mount_path))
}

fn branch_change_manifest(
    state: &AppState,
    from_branch_id: &str,
    to_branch_id: &str,
    retargeted: bool,
    retarget_status: SandboxRetargetStatus,
    retarget_message: Option<String>,
) -> ServerResult<SandboxRetargetResponse> {
    let from_branch = state.agentharborfs_snapshots.get_branch(from_branch_id)?;
    let to_branch = state.agentharborfs_snapshots.get_branch(to_branch_id)?;
    let diff = state
        .agentharborfs_snapshots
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
// The Windows symlink test skips (with an `eprintln!` explaining that
// Developer Mode / SeCreateSymbolicLinkPrivilege is required) when the
// process can't create a symlink. That skip write is test-scoped
// diagnostic output; the workspace `disallowed_methods` ban targets
// production service code, not per-test skip explanations.
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn stash_basename_is_sanitized_to_one_component() {
        assert_eq!(
            sanitize_stash_basename("../tabs/dirty buffer.rs"),
            "dirty_buffer.rs"
        );
        assert_eq!(sanitize_stash_basename(r"C:\temp\dirty.bin"), "dirty.bin");
        assert_eq!(sanitize_stash_basename("../../.."), "buffer");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn stash_directory_rejects_symlinked_components() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("workspace");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&workspace).expect("create workspace");
        fs::create_dir_all(&outside).expect("create outside dir");

        // Create the `.ah` symlink cross-platform. On Windows symlink
        // creation requires Developer Mode or the
        // SeCreateSymbolicLinkPrivilege; gracefully skip the assertion when
        // neither is available so the test still exercises the symlink
        // rejection path on every host that can create symlinks.
        let link_target = workspace.join(".ah");
        let symlink_result = {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&outside, &link_target)
            }
            #[cfg(windows)]
            {
                std::os::windows::fs::symlink_dir(&outside, &link_target)
            }
        };
        if let Err(err) = symlink_result {
            #[cfg(windows)]
            {
                use std::io::ErrorKind;
                if err.kind() == ErrorKind::PermissionDenied || err.raw_os_error() == Some(1314) {
                    eprintln!(
                        "skipping: Windows symlink creation requires Developer Mode \
                         or SeCreateSymbolicLinkPrivilege (got {err:?})"
                    );
                    return;
                }
            }
            panic!("symlink .ah: {err}");
        }

        let err = stash_directory(&workspace, "task-1", "dirty.rs", true)
            .expect_err("symlinked stash component must be rejected");
        assert!(
            matches!(err, ServerError::BadRequest(message) if message.contains("must not be a symlink"))
        );
        assert!(!outside.join("stash").exists());
    }
}
