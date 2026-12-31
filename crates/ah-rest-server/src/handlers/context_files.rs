// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task-associated context-files REST API.
//!
//! Long-horizon loop drivers (and their manager agents) accumulate
//! mid-run state in files inside the task workspace's `.ah/` directory:
//! curated backlogs, dispatcher prompt templates, learned-context caches,
//! process-observation logs, user-instruction inboxes, and so on. This
//! module exposes those files over the REST API so an external UI (or
//! the user, via a CLI / extension) can inspect and edit them while
//! the loop is running.
//!
//! The API is **deliberately generic**: it lists files without
//! interpreting their content. Each entry advertises a stable `name`,
//! the absolute `path`, a one-line `purpose`, plus `editable` and
//! `appendOnly` flags. Interpretation of edits is the manager agent's
//! job. See [`specs/Long-Horizon-Task-Execution.md`] for the
//! design intent.
//!
//! Endpoints
//! ---------
//! - `GET    /api/v1/tasks/{taskId}/context-files`
//! - `GET    /api/v1/tasks/{taskId}/context-files/{name}`
//! - `PUT    /api/v1/tasks/{taskId}/context-files/{name}`
//! - `POST   /api/v1/tasks/{taskId}/context-files/{name}/append`
//!
//! Listing merges entries explicitly registered at task creation time
//! (`CreateTaskRequest.taskContextFiles`) with files auto-discovered
//! under `<workspace>/.ah/` at request time. Registered entries win on
//! `name` collisions.
//!
//! Path-traversal safety: the per-file endpoints look up the absolute
//! path **through the registered/auto-discovered list**, never by
//! interpreting the URL `{name}` as a path. `{name}` is additionally
//! constrained to `^[a-z0-9][a-z0-9-]{0,62}$`. Registered paths must
//! resolve inside `<workspace>/.ah/`, and auto-discovery ignores
//! symlinks so a workspace cannot expose arbitrary host files.

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use crate::workspace_files::{Links, WorkspaceFiles};
use ah_local_db::{TaskStore, TenantContext};
use ah_rest_api_contract::{
    AppendContextFileRequest, ContextFile, ContextFileSource, ListContextFilesResponse,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::collections::BTreeMap;
use std::path::{Path as FilePath, PathBuf};

// =============================================================================
// Discovery + lookup helpers
// =============================================================================

/// Build the merged list of context files for a task, populating the
/// filesystem-derived metadata fields (`last_modified`, `size`, `etag`).
///
/// The merge rule: registered entries (from `CreateTaskRequest`) win on
/// `name` collisions; auto-discovered entries from `<workspace>/.ah/`
/// fill in everything else. Auto-discovered entries are always
/// `editable: true`, `append_only: false`, with `purpose` left empty —
/// the daemon has no semantic knowledge of unregistered files. The list comes
/// with the path of the task's workspace, which every file in it lies below.
async fn build_listing(
    state: &AppState,
    task_id: &str,
    tenant_ctx: &TenantContext,
) -> ServerResult<(Option<String>, Vec<ContextFile>)> {
    // Verify the task exists. We use the database TaskStore so the
    // semantics line up with the rest of the task endpoints.
    let task_store = TaskStore::for_database(state.db.as_ref(), tenant_ctx);
    let task = task_store
        .get(&ah_local_db::TaskId(task_id.to_string()))
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to look up task: {e}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.to_string()))?;
    // Context files live in the task's workspace `.ah/`. A hosted task's
    // workspace is on its executor; its listing is built there
    // (`hosted::listing`), and the handlers never reach this function.
    crate::hosted_placement::refuse_server_filesystem(&state.config, "Task context files")?;

    let registered = state.task_context_files.get(task_id).await.unwrap_or_default();
    let workspace_path = task.workspace_path.clone();

    // The merge stats every entry and walks `<workspace>/.ah/` — all blocking
    // fs I/O. Run it on a blocking thread so the async worker is not stalled.
    let task_id_for_listing = task_id.to_string();
    tokio::task::spawn_blocking(move || {
        // Start with registered entries by name. Treat stale or legacy
        // registry entries that point outside `<workspace>/.ah/` as absent so
        // all read/write handlers inherit the same path policy from lookup.
        let mut by_name: BTreeMap<String, ContextFile> = BTreeMap::new();
        for mut file in registered {
            let Some(ref ws_path) = workspace_path else {
                tracing::warn!(
                    task_id = %task_id_for_listing,
                    name = %file.name,
                    "Skipping registered context file for task without workspace path"
                );
                continue;
            };
            if let Err(e) = validate_registered_context_file_path(ws_path, &file.path) {
                tracing::warn!(
                    task_id = %task_id_for_listing,
                    name = %file.name,
                    path = %file.path,
                    error = %e,
                    "Skipping unsafe registered context file"
                );
                continue;
            }
            file.source = ContextFileSource::Registered;
            populate_fs_metadata(&mut file);
            by_name.insert(file.name.clone(), file);
        }

        // Auto-discover under `<workspace>/.ah/` and merge in anything not
        // already covered by name (files of the same name registered
        // explicitly take precedence — that's the contract).
        if let Some(ref ws_path) = workspace_path {
            for mut auto in auto_discover(ws_path) {
                if !by_name.contains_key(&auto.name) {
                    auto.source = ContextFileSource::AutoDiscovered;
                    populate_fs_metadata(&mut auto);
                    by_name.insert(auto.name.clone(), auto);
                }
            }
        }

        (workspace_path, by_name.into_values().collect::<Vec<_>>())
    })
    .await
    .map_err(|e| ServerError::Internal(format!("context-file listing task failed: {e}")))
}

/// Validate a task-registered context-file path.
///
/// Registered context files are absolute daemon host paths, but the REST API
/// later dereferences those paths for read and write operations. Keep that
/// capability scoped to files under the task workspace's `.ah/` directory.
pub(crate) fn validate_registered_context_file_path(
    workspace_path: &str,
    raw_path: &str,
) -> Result<(), String> {
    let workspace = FilePath::new(workspace_path);
    if !workspace.is_absolute() {
        return Err(format!(
            "workspace_path '{}' must be an absolute path when taskContextFiles are provided",
            workspace_path
        ));
    }

    let target = FilePath::new(raw_path);
    if !target.is_absolute() {
        return Err(format!(
            "taskContextFiles path '{}' must be an absolute path",
            raw_path
        ));
    }
    if target
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(format!(
            "taskContextFiles path '{}' must not contain '..' components",
            raw_path
        ));
    }

    let ah_root = workspace.join(".ah");
    if std::fs::symlink_metadata(&ah_root)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(format!(
            "workspace context directory '{}' must not be a symlink",
            ah_root.display()
        ));
    }
    let normalized_ah_root = normalize_context_path_for_validation(&ah_root)?;
    let normalized_target = normalize_context_path_for_validation(target)?;

    if !normalized_target.starts_with(&normalized_ah_root) {
        return Err(format!(
            "taskContextFiles path '{}' must resolve inside workspace context directory '{}'",
            raw_path,
            ah_root.display()
        ));
    }

    Ok(())
}

fn normalize_context_path_for_validation(path: &FilePath) -> Result<PathBuf, String> {
    let normalized = normalize_context_path_components(path)?;
    if normalized.exists() {
        return Ok(dunce::canonicalize(&normalized).unwrap_or(normalized));
    }

    canonicalize_context_existing_ancestor(&normalized)
}

fn canonicalize_context_existing_ancestor(path: &FilePath) -> Result<PathBuf, String> {
    let mut ancestor = path;
    let mut suffix = Vec::new();

    while !ancestor.exists() {
        let Some(file_name) = ancestor.file_name() else {
            return Ok(path.to_path_buf());
        };
        suffix.push(file_name.to_os_string());
        ancestor = ancestor
            .parent()
            .ok_or_else(|| "Path traversal above root not allowed".to_string())?;
    }

    let mut canonical = dunce::canonicalize(ancestor).unwrap_or_else(|_| {
        normalize_context_path_components(ancestor).unwrap_or_else(|_| ancestor.to_path_buf())
    });
    for component in suffix.iter().rev() {
        canonical.push(component);
    }
    Ok(canonical)
}

fn normalize_context_path_components(path: &FilePath) -> Result<PathBuf, String> {
    let mut normalized = PathBuf::new();

    for component in path.components() {
        match component {
            std::path::Component::RootDir => {
                normalized.push(std::path::MAIN_SEPARATOR_STR);
            }
            std::path::Component::Normal(c) => {
                normalized.push(c);
            }
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    return Err("Path traversal above root not allowed".to_string());
                }
            }
            std::path::Component::CurDir => {}
            std::path::Component::Prefix(prefix) => {
                normalized.push(prefix.as_os_str());
            }
        }
    }

    Ok(normalized)
}

/// Stat the file at `file.path` and populate `last_modified`, `size`,
/// and `etag`. If the file does not yet exist or stat fails, the
/// fields are left empty/None — the entry is still reported (so the
/// UI can surface a "not yet created" placeholder).
fn populate_fs_metadata(file: &mut ContextFile) {
    let path = FilePath::new(&file.path);
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_file() => {
            file.size = None;
            file.last_modified = String::new();
            file.etag = String::new();
        }
        Ok(meta) => {
            file.size = Some(meta.len());
            if let Ok(modified) = meta.modified() {
                file.last_modified = httpdate_or_rfc3339(modified);
            }
            file.etag = compute_etag(&file.path, &meta);
        }
        Err(_) => {
            file.size = None;
            file.last_modified = String::new();
            file.etag = String::new();
        }
    }
}

/// Format a [`SystemTime`] as RFC3339 (UTC). Used for the `lastModified`
/// JSON field. The HTTP `Last-Modified` header uses the IMF-fixdate
/// format, formatted separately via [`format_http_date`].
fn httpdate_or_rfc3339(time: std::time::SystemTime) -> String {
    let dt: chrono::DateTime<chrono::Utc> = time.into();
    dt.to_rfc3339()
}

/// Format a [`SystemTime`] as an HTTP `Last-Modified` IMF-fixdate string,
/// e.g. `Sun, 06 Nov 1994 08:49:37 GMT`.
fn format_http_date(time: std::time::SystemTime) -> String {
    httpdate::fmt_http_date(time)
}

/// Compute a strong ETag from path + mtime + size. The mtime is
/// expressed in nanos-since-epoch so two writes inside the same second
/// produce different ETags as long as the underlying filesystem
/// supports sub-second precision. The path is included to keep ETags
/// distinct across registered entries that happen to coincide in size
/// and mtime.
fn compute_etag(path: &str, meta: &std::fs::Metadata) -> String {
    let nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    compute_etag_parts(path, nanos, meta.len())
}

/// [`compute_etag`] from its parts, for a file stat'ed on a hosted task's
/// executor.
fn compute_etag_parts(path: &str, modified_nanos: u128, len: u64) -> String {
    // Hash to keep the ETag short and avoid leaking the path verbatim.
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    modified_nanos.hash(&mut h);
    len.hash(&mut h);
    format!("\"{:016x}\"", h.finish())
}

/// Auto-discover regular files directly inside `<workspace>/.ah/` and
/// turn each into an unregistered [`ContextFile`] entry.
///
/// Discovery is intentionally shallow (one directory level) to keep the
/// listing small and avoid surprising the user with deeply-nested loop
/// driver state. Hidden files (leading `.`) and any file whose name
/// can't be normalised into a valid `name` (per the public regex) are
/// skipped silently.
fn auto_discover(workspace_path: &str) -> Vec<ContextFile> {
    let dir = FilePath::new(workspace_path).join(".ah");
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        _ => return Vec::new(),
    }
    let entries = match std::fs::read_dir(&dir) {
        Ok(it) => it,
        Err(_) => return Vec::new(),
    };

    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() => {}
            _ => continue,
        }
        let Some(path_str) = path.to_str() else {
            continue;
        };
        if validate_registered_context_file_path(workspace_path, path_str).is_err() {
            continue;
        }
        let file_name = match path.file_name().and_then(|s| s.to_str()) {
            Some(s) => s,
            None => continue,
        };
        if file_name.starts_with('.') {
            continue;
        }
        let Some(name) = derive_name(file_name) else {
            continue;
        };
        out.push(ContextFile {
            name,
            path: path.to_string_lossy().into_owned(),
            purpose: String::new(),
            editable: true,
            append_only: false,
            last_modified: String::new(),
            size: None,
            etag: String::new(),
            source: ContextFileSource::AutoDiscovered,
        });
    }
    out
}

/// Derive a kebab-case `name` from a filename. Strips the file
/// extension and lowercases ASCII letters; underscores become dashes.
/// Returns `None` if the resulting name doesn't validate.
fn derive_name(file_name: &str) -> Option<String> {
    let stem = FilePath::new(file_name).file_stem().and_then(|s| s.to_str())?;
    let mut out = String::with_capacity(stem.len());
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if ch == '_' || ch == '-' || ch == '.' {
            out.push('-');
        } else {
            // Drop unsupported characters; tolerated since this is
            // best-effort discovery, not a contract.
            return None;
        }
    }
    if ContextFile::validate_name(&out).is_ok() {
        Some(out)
    } else {
        None
    }
}

/// Locate a single context file entry by `name`. Builds the merged
/// listing and picks the entry. Returns 404 if no entry matches —
/// **never** treats the URL `{name}` as a path. Validates `name`
/// against the public regex first.
async fn lookup_entry(
    state: &AppState,
    task_id: &str,
    tenant_ctx: &TenantContext,
    name: &str,
) -> ServerResult<(ContextFile, ContextPlace)> {
    ContextFile::validate_name(name).map_err(ServerError::BadRequest)?;
    let (workspace, listing) = build_listing(state, task_id, tenant_ctx).await?;
    let entry = listing.into_iter().find(|f| f.name == name);
    let (Some(entry), Some(workspace)) = (entry, workspace) else {
        return Err(ServerError::NotFound(format!(
            "context file '{}' not found for task",
            name
        )));
    };
    let path = entry.path.clone();
    let place = tokio::task::spawn_blocking(move || ContextPlace::of(&workspace, &path))
        .await
        .map_err(|e| ServerError::Internal(format!("context-file lookup task failed: {e}")))?
        .map_err(ServerError::Internal)?;
    Ok((entry, place))
}

/// The most bytes of a context file that are read.
pub(super) const CONTEXT_FILE_LIMIT: u64 = 64 * 1024 * 1024;

/// Where a context file is: it is reached from the workspace without following
/// a link and used only as a regular file ([`WorkspaceFiles`]), since sessions
/// write in the workspace too.
struct ContextPlace {
    workspace: PathBuf,
    /// Relative to the workspace.
    relative: PathBuf,
}

impl ContextPlace {
    /// The place of `path`, which [`validate_registered_context_file_path`]
    /// accepted for `workspace`. The two can name the workspace differently,
    /// through a link above it.
    fn of(workspace: &str, path: &str) -> Result<Self, String> {
        let (workspace, path) = (PathBuf::from(workspace), FilePath::new(path));
        let relative = match path.strip_prefix(&workspace) {
            Ok(relative) => relative.to_path_buf(),
            Err(_) => {
                // Only the workspace's own name is resolved: a link below it
                // stays in the relative path, which is not followed.
                let outside =
                    || format!("context file '{}' is outside its workspace", path.display());
                let real = dunce::canonicalize(&workspace).map_err(|_| outside())?;
                let above: Vec<_> = path.ancestors().collect();
                let named = above
                    .into_iter()
                    .rev()
                    .find(|folder| dunce::canonicalize(folder).is_ok_and(|folder| folder == real))
                    .ok_or_else(outside)?;
                path.strip_prefix(named).map_err(|_| outside())?.to_path_buf()
            }
        };
        Ok(Self {
            workspace,
            relative,
        })
    }

    fn read(&self) -> std::io::Result<Vec<u8>> {
        WorkspaceFiles::open(&self.workspace)?.read(
            &self.relative,
            CONTEXT_FILE_LIMIT,
            Links::Refused,
            |_| true,
        )
    }

    fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        WorkspaceFiles::open_or_make(&self.workspace)?.write(&self.relative, bytes)
    }

    fn append(&self, bytes: &[u8]) -> std::io::Result<()> {
        WorkspaceFiles::open_or_make(&self.workspace)?.append(&self.relative, bytes)
    }
}

// =============================================================================
// Handlers
// =============================================================================

/// `GET /api/v1/tasks/{taskId}/context-files`
///
/// Returns the merged list of registered + auto-discovered context
/// files for the task, with filesystem metadata populated.
pub async fn list_context_files(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Json<ListContextFilesResponse>> {
    if crate::hosted_workspace::served_by_executors(&state) {
        let (_, files) = hosted::listing(&state, &task_id, &tenant_ctx).await?;
        return Ok(Json(ListContextFilesResponse {
            files: files.into_iter().map(|(file, _)| file).collect(),
        }));
    }
    let (_, files) = build_listing(&state, &task_id, &tenant_ctx).await?;
    Ok(Json(ListContextFilesResponse { files }))
}

/// `GET /api/v1/tasks/{taskId}/context-files/{name}`
///
/// Returns the file's UTF-8 content with `Content-Type: text/plain`,
/// plus `ETag` and `Last-Modified` headers. 404 if the name isn't in
/// the listing.
pub async fn get_context_file(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, name)): Path<(String, String)>,
) -> ServerResult<Response> {
    if crate::hosted_workspace::served_by_executors(&state) {
        return hosted::get(&state, &task_id, &tenant_ctx, &name).await;
    }
    let (entry, place) = lookup_entry(&state, &task_id, &tenant_ctx, &name).await?;

    // Read the file and re-stat for Last-Modified on a blocking thread so the
    // async worker is not stalled while serving the content.
    let read_path = entry.path.clone();
    let read_name = name.clone();
    let (bytes, last_modified) = tokio::task::spawn_blocking(move || {
        let bytes = place.read().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => ServerError::NotFound(format!(
                "context file '{}' not yet created on disk",
                read_name
            )),
            std::io::ErrorKind::FileTooLarge => {
                ServerError::PayloadTooLarge(format!("Failed to read context file: {e}"))
            }
            _ => ServerError::Internal(format!("Failed to read context file: {e}")),
        })?;
        let last_modified = std::fs::symlink_metadata(&read_path)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .map(format_http_date);
        Ok::<_, ServerError>((bytes, last_modified))
    })
    .await
    .map_err(|e| ServerError::Internal(format!("context-file read task failed: {e}")))??;

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    if !entry.etag.is_empty() {
        if let Ok(v) = HeaderValue::from_str(&entry.etag) {
            headers.insert(header::ETAG, v);
        }
    }
    if let Some(modified) = last_modified {
        if let Ok(v) = HeaderValue::from_str(&modified) {
            headers.insert(header::LAST_MODIFIED, v);
        }
    }

    Ok((StatusCode::OK, headers, bytes).into_response())
}

/// `PUT /api/v1/tasks/{taskId}/context-files/{name}`
///
/// Replaces the file's content with the request body (UTF-8 text).
/// Honours `If-Match` and `If-Unmodified-Since` for optimistic
/// concurrency; mismatches yield 412. 403 for non-editable entries.
/// Append-only entries are rejected with 405-style 403 instructing
/// the caller to use the sibling `/append` endpoint (we use 403 here
/// because the resource exists and the method is allowed at the path
/// level — the daemon is just refusing to overwrite).
pub async fn put_context_file(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: String,
) -> ServerResult<Response> {
    if crate::hosted_workspace::served_by_executors(&state) {
        return hosted::put(&state, &task_id, &tenant_ctx, &name, &headers, body).await;
    }
    let (entry, place) = lookup_entry(&state, &task_id, &tenant_ctx, &name).await?;

    if !entry.editable {
        return Err(ServerError::Forbidden(format!(
            "context file '{}' is registered as non-editable",
            name
        )));
    }
    if entry.append_only {
        return Err(ServerError::Forbidden(format!(
            "context file '{}' is append-only; use POST .../{}/append instead",
            name, name
        )));
    }

    // Optimistic concurrency. Only enforced when present.
    if let Some(if_match) = headers.get(header::IF_MATCH).and_then(|v| v.to_str().ok()) {
        let trimmed = if_match.trim();
        if trimmed != "*" && trimmed != entry.etag {
            return Err(ServerError::PreconditionFailed(format!(
                "If-Match '{}' does not match current ETag '{}'",
                trimmed, entry.etag
            )));
        }
    }
    // Parse the optional If-Unmodified-Since precondition; the actual stat is
    // performed inside the blocking section below.
    let if_unmodified_since = headers
        .get(header::IF_UNMODIFIED_SINCE)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| {
            httpdate::parse_http_date(raw).ok().map(|parsed| (raw.to_string(), parsed))
        });

    // Enforce the precondition (a stat), write atomically, and re-stat for the
    // response — all blocking fs I/O — on a blocking thread.
    let write_path = entry.path.clone();
    let write_name = name.clone();
    let body_bytes = body.into_bytes();
    let (new_etag, new_modified, new_size) = tokio::task::spawn_blocking(move || {
        if let Some((raw, parsed)) = if_unmodified_since {
            if let Ok(meta) = std::fs::symlink_metadata(&write_path) {
                if let Ok(modified) = meta.modified() {
                    if modified > parsed {
                        return Err(ServerError::PreconditionFailed(format!(
                            "context file modified after If-Unmodified-Since: {}",
                            raw
                        )));
                    }
                }
            }
        }

        place.write(&body_bytes).map_err(|e| {
            ServerError::Internal(format!(
                "Failed to write context file '{}': {}",
                write_name, e
            ))
        })?;

        // Re-stat to produce a fresh ETag for the response.
        let new_meta = std::fs::symlink_metadata(&write_path)
            .ok()
            .filter(|meta| meta.file_type().is_file());
        let new_etag = new_meta.as_ref().map(|m| compute_etag(&write_path, m)).unwrap_or_default();
        let new_modified = new_meta.as_ref().and_then(|m| m.modified().ok()).map(format_http_date);
        let new_size = new_meta.map(|m| m.len()).unwrap_or(0);
        Ok::<_, ServerError>((new_etag, new_modified, new_size))
    })
    .await
    .map_err(|e| ServerError::Internal(format!("context-file write task failed: {e}")))??;

    let mut resp_headers = HeaderMap::new();
    if !new_etag.is_empty() {
        if let Ok(v) = HeaderValue::from_str(&new_etag) {
            resp_headers.insert(header::ETAG, v);
        }
    }
    if let Some(d) = new_modified {
        if let Ok(v) = HeaderValue::from_str(&d) {
            resp_headers.insert(header::LAST_MODIFIED, v);
        }
    }
    resp_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );

    let body = serde_json::json!({
        "name": entry.name,
        "size": new_size,
        "etag": new_etag,
    });

    Ok((StatusCode::OK, resp_headers, Json(body)).into_response())
}

/// `POST /api/v1/tasks/{taskId}/context-files/{name}/append`
///
/// Appends `text` to the file. The file is created if it does not yet
/// exist. Refused for entries with `editable: false`. Useful for
/// `appendOnly` inboxes (process-observation logs, user-instruction
/// queues) where multiple writers should not race on full-file PUTs.
pub async fn append_context_file(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, name)): Path<(String, String)>,
    Json(req): Json<AppendContextFileRequest>,
) -> ServerResult<Response> {
    if crate::hosted_workspace::served_by_executors(&state) {
        return hosted::append(&state, &task_id, &tenant_ctx, &name, &req).await;
    }
    let (entry, place) = lookup_entry(&state, &task_id, &tenant_ctx, &name).await?;

    if !entry.editable && !entry.append_only {
        return Err(ServerError::Forbidden(format!(
            "context file '{}' is non-editable",
            name
        )));
    }

    // Create the parent directory, append, and re-stat — all blocking fs I/O —
    // on a blocking thread so the async worker is not stalled.
    let path: PathBuf = entry.path.clone().into();
    let etag_path = entry.path.clone();
    let append_name = name.clone();
    let text = req.text.clone();
    let appended_bytes = req.text.len();
    let (size, etag) = tokio::task::spawn_blocking(move || {
        place.append(text.as_bytes()).map_err(|e| {
            ServerError::Internal(format!("Failed to append to '{append_name}': {e}"))
        })?;

        let meta = std::fs::symlink_metadata(&path).ok().filter(|meta| meta.file_type().is_file());
        let etag = meta.as_ref().map(|m| compute_etag(&etag_path, m)).unwrap_or_default();
        let size = meta.map(|m| m.len()).unwrap_or(0);
        Ok::<_, ServerError>((size, etag))
    })
    .await
    .map_err(|e| ServerError::Internal(format!("context-file append task failed: {e}")))??;

    let body = serde_json::json!({
        "name": entry.name,
        "size": size,
        "etag": etag,
        "appendedBytes": appended_bytes,
    });
    Ok((StatusCode::OK, Json(body)).into_response())
}

// =============================================================================
// Hosted: the task's context files on its executor
// =============================================================================

/// The path of a registered context file relative to a hosted task's
/// workspace, below `.ah/`.
///
/// A hosted task's workspace is on its executor, so the registered absolute
/// path is checked LEXICALLY against the task's workspace path (this server
/// never resolves it on its own disk): it must name a file below
/// `<workspace>/.ah/`, with no `.` or `..` component. The executor confines the
/// relative path below the workspace again, symbolic links included.
pub(crate) fn hosted_context_relative_path(
    workspace_path: &str,
    raw_path: &str,
) -> Result<String, String> {
    fn normalized(path: &str) -> String {
        path.replace('\\', "/").trim_end_matches('/').to_string()
    }
    let looks_absolute = |path: &str| {
        let bytes = path.as_bytes();
        path.starts_with('/')
            || (bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'/' || bytes[2] == b'\\'))
    };
    if !looks_absolute(workspace_path) {
        return Err(format!(
            "workspace_path '{workspace_path}' must be an absolute path when taskContextFiles are provided"
        ));
    }
    if !looks_absolute(raw_path) {
        return Err(format!(
            "taskContextFiles path '{raw_path}' must be an absolute path"
        ));
    }
    let root = normalized(workspace_path);
    let path = normalized(raw_path);
    let relative = path
        .strip_prefix(&root)
        .and_then(|rest| rest.strip_prefix('/'))
        .ok_or_else(|| {
            format!(
                "taskContextFiles path '{raw_path}' must resolve inside workspace context directory '{root}/.ah'"
            )
        })?;
    ah_executor_control_proto::workspace::validate_relative_path(
        relative,
        ah_executor_control_proto::WorkspaceScope::TaskState,
    )
    .map_err(|refusal| format!("taskContextFiles path '{raw_path}' is refused: {refusal}"))?;
    Ok(relative.to_string())
}

mod hosted {
    //! The context-files API of a hosted task, served from the task's
    //! workspace on its executor
    //! ([`crate::hosted_workspace::HostedWorkspace::for_task`]). The listing,
    //! the ETags and the preconditions are the local ones, computed from the
    //! executor's metadata.

    use super::*;
    use crate::hosted_workspace::HostedWorkspace;
    use ah_executor_control_proto::workspace::{
        MAX_WORKSPACE_READ_BYTES, MAX_WORKSPACE_WRITE_BYTES,
    };
    use ah_executor_control_proto::{WorkspaceEntry, WorkspaceEntryKind, WorkspaceScope};

    fn modified_time(entry: &WorkspaceEntry) -> Option<std::time::SystemTime> {
        entry
            .modified_unix_nanos
            .map(|nanos| std::time::UNIX_EPOCH + std::time::Duration::from_nanos(nanos))
    }

    /// [`populate_fs_metadata`] from the executor's metadata.
    fn populate(file: &mut ContextFile, entry: Option<&WorkspaceEntry>) {
        match entry {
            Some(entry) if entry.kind == WorkspaceEntryKind::File => {
                file.size = Some(entry.size);
                if let Some(modified) = modified_time(entry) {
                    file.last_modified = httpdate_or_rfc3339(modified);
                }
                file.etag = compute_etag_parts(
                    &file.path,
                    u128::from(entry.modified_unix_nanos.unwrap_or(0)),
                    entry.size,
                );
            }
            _ => {
                file.size = None;
                file.last_modified = String::new();
                file.etag = String::new();
            }
        }
    }

    /// The merged listing of a hosted task, each entry with its path relative
    /// to the task's workspace, and the workspace it was read from.
    pub(super) async fn listing(
        state: &AppState,
        task_id: &str,
        tenant_ctx: &TenantContext,
    ) -> ServerResult<(HostedWorkspace, Vec<(ContextFile, String)>)> {
        let task = TaskStore::for_database(state.db.as_ref(), tenant_ctx)
            .get(&ah_local_db::TaskId(task_id.to_string()))
            .await
            .map_err(|e| ServerError::Internal(format!("Failed to look up task: {e}")))?
            .ok_or_else(|| ServerError::TaskNotFound(task_id.to_string()))?;
        let workspace = HostedWorkspace::for_task(state, tenant_ctx, &task).await?;
        let root = workspace.root().to_string();
        let registered = state.task_context_files.get(task_id).await.unwrap_or_default();

        let mut by_name: BTreeMap<String, (ContextFile, String)> = BTreeMap::new();
        for mut file in registered {
            let relative = match hosted_context_relative_path(&root, &file.path) {
                Ok(relative) => relative,
                Err(error) => {
                    tracing::warn!(
                        task_id = %task_id,
                        name = %file.name,
                        path = %file.path,
                        error = %error,
                        "Skipping unsafe registered context file"
                    );
                    continue;
                }
            };
            file.source = ContextFileSource::Registered;
            let entry = workspace.stat(WorkspaceScope::TaskState, &relative).await?;
            populate(&mut file, entry.as_ref());
            by_name.insert(file.name.clone(), (file, relative));
        }

        // `<workspace>/.ah/`, one level, regular files only: what
        // `auto_discover` finds locally.
        let entries = workspace
            .list(
                WorkspaceScope::TaskState,
                ".ah",
                1,
                ah_executor_control_proto::workspace::MAX_WORKSPACE_LIST_ENTRIES,
            )
            .await?
            .unwrap_or_default();
        for entry in entries {
            if entry.kind != WorkspaceEntryKind::File {
                continue;
            }
            let Some(file_name) = entry.path.strip_prefix(".ah/") else {
                continue;
            };
            if file_name.starts_with('.') || file_name.contains('/') {
                continue;
            }
            let Some(name) = derive_name(file_name) else {
                continue;
            };
            if by_name.contains_key(&name) {
                continue;
            }
            let mut file = ContextFile {
                name,
                path: format!("{}/{}", root.trim_end_matches(['/', '\\']), entry.path),
                purpose: String::new(),
                editable: true,
                append_only: false,
                last_modified: String::new(),
                size: None,
                etag: String::new(),
                source: ContextFileSource::AutoDiscovered,
            };
            populate(&mut file, Some(&entry));
            by_name.insert(file.name.clone(), (file, entry.path.clone()));
        }
        Ok((workspace, by_name.into_values().collect()))
    }

    async fn lookup(
        state: &AppState,
        task_id: &str,
        tenant_ctx: &TenantContext,
        name: &str,
    ) -> ServerResult<(HostedWorkspace, ContextFile, String)> {
        ContextFile::validate_name(name).map_err(ServerError::BadRequest)?;
        let (workspace, files) = listing(state, task_id, tenant_ctx).await?;
        let (file, relative) =
            files.into_iter().find(|(file, _)| file.name == name).ok_or_else(|| {
                ServerError::NotFound(format!("context file '{}' not found for task", name))
            })?;
        Ok((workspace, file, relative))
    }

    pub(super) async fn get(
        state: &AppState,
        task_id: &str,
        tenant_ctx: &TenantContext,
        name: &str,
    ) -> ServerResult<Response> {
        let (workspace, entry, relative) = lookup(state, task_id, tenant_ctx, name).await?;
        let file = workspace
            .read(
                WorkspaceScope::TaskState,
                &relative,
                MAX_WORKSPACE_READ_BYTES,
            )
            .await?
            .ok_or_else(|| {
                ServerError::NotFound(format!("context file '{}' not yet created on disk", name))
            })?;
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        if !entry.etag.is_empty() {
            if let Ok(v) = HeaderValue::from_str(&entry.etag) {
                headers.insert(header::ETAG, v);
            }
        }
        if let Some(modified) = modified_time(&file.entry).map(format_http_date) {
            if let Ok(v) = HeaderValue::from_str(&modified) {
                headers.insert(header::LAST_MODIFIED, v);
            }
        }
        Ok((StatusCode::OK, headers, file.bytes).into_response())
    }

    pub(super) async fn put(
        state: &AppState,
        task_id: &str,
        tenant_ctx: &TenantContext,
        name: &str,
        headers: &HeaderMap,
        body: String,
    ) -> ServerResult<Response> {
        let (workspace, entry, relative) = lookup(state, task_id, tenant_ctx, name).await?;
        if !entry.editable {
            return Err(ServerError::Forbidden(format!(
                "context file '{}' is registered as non-editable",
                name
            )));
        }
        if entry.append_only {
            return Err(ServerError::Forbidden(format!(
                "context file '{}' is append-only; use POST .../{}/append instead",
                name, name
            )));
        }
        if let Some(if_match) = headers.get(header::IF_MATCH).and_then(|v| v.to_str().ok()) {
            let trimmed = if_match.trim();
            if trimmed != "*" && trimmed != entry.etag {
                return Err(ServerError::PreconditionFailed(format!(
                    "If-Match '{}' does not match current ETag '{}'",
                    trimmed, entry.etag
                )));
            }
        }
        if let Some((raw, parsed)) = headers
            .get(header::IF_UNMODIFIED_SINCE)
            .and_then(|v| v.to_str().ok())
            .and_then(|raw| httpdate::parse_http_date(raw).ok().map(|parsed| (raw, parsed)))
        {
            let current = workspace.stat(WorkspaceScope::TaskState, &relative).await?;
            if current
                .as_ref()
                .and_then(modified_time)
                .is_some_and(|modified| modified > parsed)
            {
                return Err(ServerError::PreconditionFailed(format!(
                    "context file modified after If-Unmodified-Since: {}",
                    raw
                )));
            }
        }
        let written = workspace
            .write(
                &relative,
                body.as_bytes(),
                false,
                None,
                MAX_WORKSPACE_WRITE_BYTES,
            )
            .await
            .map_err(|err| match err {
                ServerError::Internal(detail) => ServerError::Internal(format!(
                    "Failed to write context file '{}': {}",
                    name, detail
                )),
                other => other,
            })?;
        let new_etag = compute_etag_parts(
            &entry.path,
            u128::from(written.modified_unix_nanos.unwrap_or(0)),
            written.size,
        );
        let mut resp_headers = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(&new_etag) {
            resp_headers.insert(header::ETAG, v);
        }
        if let Some(d) = modified_time(&written).map(format_http_date) {
            if let Ok(v) = HeaderValue::from_str(&d) {
                resp_headers.insert(header::LAST_MODIFIED, v);
            }
        }
        resp_headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let body = serde_json::json!({
            "name": entry.name,
            "size": written.size,
            "etag": new_etag,
        });
        Ok((StatusCode::OK, resp_headers, Json(body)).into_response())
    }

    pub(super) async fn append(
        state: &AppState,
        task_id: &str,
        tenant_ctx: &TenantContext,
        name: &str,
        req: &AppendContextFileRequest,
    ) -> ServerResult<Response> {
        let (workspace, entry, relative) = lookup(state, task_id, tenant_ctx, name).await?;
        if !entry.editable && !entry.append_only {
            return Err(ServerError::Forbidden(format!(
                "context file '{}' is non-editable",
                name
            )));
        }
        let written = workspace
            .write(
                &relative,
                req.text.as_bytes(),
                true,
                None,
                MAX_WORKSPACE_WRITE_BYTES,
            )
            .await?;
        let etag = compute_etag_parts(
            &entry.path,
            u128::from(written.modified_unix_nanos.unwrap_or(0)),
            written.size,
        );
        let body = serde_json::json!({
            "name": entry.name,
            "size": written.size,
            "etag": etag,
            "appendedBytes": req.text.len(),
        });
        Ok((StatusCode::OK, Json(body)).into_response())
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn derive_name_lowercases_and_strips_extension() {
        assert_eq!(derive_name("backlog.md"), Some("backlog".to_string()));
        assert_eq!(
            derive_name("Process_Observations.md"),
            Some("process-observations".to_string())
        );
        // Files starting with a digit are allowed (regex permits it).
        assert_eq!(derive_name("01-todo.md"), Some("01-todo".to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn derive_name_rejects_invalid_chars() {
        assert_eq!(derive_name("file with spaces.md"), None);
        assert_eq!(derive_name("emoji-😀.md"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn validate_name_accepts_lowercase_kebab() {
        assert!(ContextFile::validate_name("backlog").is_ok());
        assert!(ContextFile::validate_name("dispatcher-prompt").is_ok());
        assert!(ContextFile::validate_name("a").is_ok());
        assert!(ContextFile::validate_name("0").is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn validate_name_rejects_traversal_and_uppercase() {
        assert!(ContextFile::validate_name("..").is_err());
        assert!(ContextFile::validate_name("../etc/passwd").is_err());
        assert!(ContextFile::validate_name("/absolute").is_err());
        assert!(ContextFile::validate_name("Backlog").is_err());
        assert!(ContextFile::validate_name("backlog_md").is_err()); // underscore
        assert!(ContextFile::validate_name("backlog.md").is_err()); // dot
        assert!(ContextFile::validate_name("-leading-dash").is_err());
        assert!(ContextFile::validate_name("").is_err());
        let too_long = "a".repeat(64);
        assert!(ContextFile::validate_name(&too_long).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn auto_discover_skips_hidden_and_directories() {
        let tmp =
            std::env::temp_dir().join(format!("ah-context-files-test-{}", std::process::id()));
        let ah = tmp.join(".ah");
        std::fs::create_dir_all(&ah).unwrap();
        std::fs::write(ah.join("backlog.md"), b"x").unwrap();
        std::fs::write(ah.join(".hidden"), b"x").unwrap();
        std::fs::create_dir_all(ah.join("loop-state")).unwrap();

        let entries = auto_discover(tmp.to_str().unwrap());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "backlog");
        assert!(matches!(
            entries[0].source,
            ContextFileSource::AutoDiscovered
        ));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn validate_registered_context_file_path_accepts_workspace_ah_child() {
        let tmp = tempfile::tempdir().unwrap();
        let ah = tmp.path().join(".ah");
        std::fs::create_dir_all(&ah).unwrap();
        let path = ah.join("instructions.md");

        assert!(
            validate_registered_context_file_path(
                tmp.path().to_str().unwrap(),
                path.to_str().unwrap()
            )
            .is_ok()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn validate_registered_context_file_path_rejects_outside_workspace_ah() {
        let tmp = tempfile::tempdir().unwrap();
        let ah = tmp.path().join(".ah");
        std::fs::create_dir_all(&ah).unwrap();
        let outside = tmp.path().join("outside.md");

        let err = validate_registered_context_file_path(
            tmp.path().to_str().unwrap(),
            outside.to_str().unwrap(),
        )
        .unwrap_err();
        assert!(
            err.contains("must resolve inside workspace context directory"),
            "{err}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn validate_registered_context_file_path_rejects_parent_components() {
        let tmp = tempfile::tempdir().unwrap();
        let ah = tmp.path().join(".ah");
        std::fs::create_dir_all(&ah).unwrap();
        let path = ah.join("nested").join("..").join("instructions.md");

        let err = validate_registered_context_file_path(
            tmp.path().to_str().unwrap(),
            path.to_str().unwrap(),
        )
        .unwrap_err();
        assert!(err.contains("must not contain '..'"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn validate_registered_context_file_path_rejects_symlinked_ah_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real-ah");
        std::fs::create_dir_all(&real).unwrap();
        let ah = tmp.path().join(".ah");
        std::os::unix::fs::symlink(&real, &ah).unwrap();
        let path = ah.join("instructions.md");

        let err = validate_registered_context_file_path(
            tmp.path().to_str().unwrap(),
            path.to_str().unwrap(),
        )
        .unwrap_err();
        assert!(err.contains("must not be a symlink"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn auto_discover_skips_symlink_files() {
        let tmp = tempfile::tempdir().unwrap();
        let ah = tmp.path().join(".ah");
        std::fs::create_dir_all(&ah).unwrap();
        std::fs::write(ah.join("backlog.md"), b"x").unwrap();
        let outside = tmp.path().join("outside.md");
        std::fs::write(&outside, b"outside").unwrap();
        std::os::unix::fs::symlink(&outside, ah.join("outside-secret.md")).unwrap();

        let entries = auto_discover(tmp.path().to_str().unwrap());
        let names = entries.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names, vec!["backlog"]);
    }

    /// A context file is reached without following a link; an entry is added to
    /// the file itself, which others can add to as well.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_context_file_is_used_in_the_workspace_only() {
        use std::os::unix::fs::{MetadataExt as _, symlink};
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("workspace");
        let ah = workspace.join(".ah");
        std::fs::create_dir_all(ah.join("plans")).unwrap();
        let outside = tmp.path().join("outside.md");
        std::fs::write(&outside, "kept").unwrap();
        let place = |path: &FilePath| {
            ContextPlace::of(workspace.to_str().unwrap(), path.to_str().unwrap()).unwrap()
        };
        let notes = place(&ah.join("plans/notes.md"));
        assert_eq!(notes.relative, FilePath::new(".ah/plans/notes.md"));
        notes.append(b"one").unwrap();
        let first = std::fs::metadata(ah.join("plans/notes.md")).unwrap().ino();
        notes.append(b" two").unwrap();
        assert_eq!(notes.read().unwrap(), b"one two");
        let same = std::fs::metadata(ah.join("plans/notes.md")).unwrap().ino();
        assert_eq!(first, same, "an entry replaced the file");
        symlink(&outside, ah.join("plans/notes.tmp.ah-context-write")).unwrap();
        notes.write(b"new").unwrap();
        assert_eq!(notes.read().unwrap(), b"new");

        // The workspace under another name.
        let other = tmp.path().join("other-name");
        symlink(&workspace, &other).unwrap();
        let named = ContextPlace::of(
            other.to_str().unwrap(),
            ah.join("plans/notes.md").to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(named.read().unwrap(), b"new");
        assert!(ContextPlace::of(workspace.to_str().unwrap(), outside.to_str().unwrap()).is_err());

        symlink(&outside, ah.join("linked.md")).unwrap();
        std::fs::rename(ah.join("plans"), ah.join("moved")).unwrap();
        symlink(tmp.path(), ah.join("plans")).unwrap();
        // Not even a link that stays in the workspace.
        symlink("moved/notes.md", ah.join("inside.md")).unwrap();
        for path in ["linked.md", "inside.md", "plans/outside.md", "plans/new.md"] {
            let file = ah.join(path);
            let other_name =
                ContextPlace::of(other.to_str().unwrap(), file.to_str().unwrap()).unwrap();
            for place in [place(&file), other_name] {
                assert_eq!(place.relative, FilePath::new(".ah").join(path));
                assert!(place.read().is_err(), "{path}");
                assert!(place.write(b"new").is_err(), "{path}");
                assert!(place.append(b"new").is_err(), "{path}");
            }
        }
        assert_eq!(std::fs::read(ah.join("moved/notes.md")).unwrap(), b"new");
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "kept");
        assert!(!tmp.path().join("new.md").exists());
    }
}
