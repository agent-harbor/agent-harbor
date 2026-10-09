// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Human Feedback REST API endpoints
//!
//! Provides CRUD operations for feedback requests scoped to tasks.
//!
//! Routes:
//! - POST /api/v1/tasks/{id}/feedback - Create feedback request
//! - GET /api/v1/tasks/{id}/feedback - List feedback requests
//! - GET /api/v1/tasks/{id}/feedback/{fid} - Get feedback request details
//! - POST /api/v1/tasks/{id}/feedback/{fid}/respond - Submit response
//! - DELETE /api/v1/tasks/{id}/feedback/{fid} - Withdraw request
//! - GET /api/v1/tasks/{id}/feedback/{fid}/content - List feedback content
//! - GET/PUT/DELETE /api/v1/tasks/{id}/feedback/{fid}/content/*path - Manage feedback content
//! - GET /api/v1/feedback-client.js - Serve custom-form iframe helper

use crate::error::{ServerError, ServerResult};
use crate::handlers::file_content::raw_file_response;
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::state::AppState;
use ah_local_db::{
    CreateFeedbackRequestParams, FeedbackRequestFilter, FeedbackRequestId, FeedbackRequestRecord,
    FeedbackRequestStore, SessionDeliveryCompletion, SessionDeliveryState, TaskId, TaskStore,
    TenantContext,
};
use ah_rest_api_contract::{
    CreateFeedbackRequest, CreateFeedbackResponse, FeedbackAttachment, FeedbackContentFile,
    FeedbackContentListResponse, FeedbackContentPutResponse, FeedbackFilterQuery, FeedbackLinks,
    FeedbackListResponse, FeedbackResponse, FeedbackType, RespondToFeedbackRequest,
    RespondToFeedbackResponse, SessionEvent, SessionLogLevel, WithdrawFeedbackResponse,
};
use axum::{
    Extension, Json,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{
        HeaderMap, HeaderName, HeaderValue, StatusCode,
        header::{ACCEPT, CACHE_CONTROL, CONTENT_TYPE},
    },
    response::{IntoResponse, Response},
};
use chrono::{DateTime, SecondsFormat, Utc};
use std::{
    fs,
    path::{Component, Path as FsPath, PathBuf},
    time::UNIX_EPOCH,
};

const FEEDBACK_CONTENT_FILE_LIMIT_BYTES: u64 = 50 * 1024 * 1024;
const FEEDBACK_CONTENT_TOTAL_LIMIT_BYTES: u64 = 500 * 1024 * 1024;
const FEEDBACK_CONTENT_MAX_PATH_BYTES: usize = 1024;
const FEEDBACK_CONTENT_CSP: &str = "sandbox allow-scripts; default-src 'self' 'unsafe-inline' data: blob: https:; connect-src 'self'; frame-src 'self' https:; form-action 'none'; base-uri 'none'";
const FEEDBACK_CONTENT_CACHE_CONTROL: &str = "private, no-store";
const FEEDBACK_CLIENT_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
const FEEDBACK_CLIENT_VERSION: &str = "1.0.0";
const FEEDBACK_PROTOCOL: &str = "ah.feedback.v1";

const FEEDBACK_CLIENT_JS: &str = r#"(function () {
  'use strict';
  const protocol = 'ah.feedback.v1';
  const version = '1.0.0';
  const match = window.location.pathname.match(/\/tasks\/([^/]+)\/feedback\/([^/]+)\/content(?:\/|$)/);
  const taskId = match ? decodeURIComponent(match[1]) : '';
  const feedbackId = match ? decodeURIComponent(match[2]) : '';
  const initHandlers = [];
  let initialized = false;
  function envelope(type, payload) {
    const message = { protocol, version, type, feedbackId };
    if (payload !== undefined) message.payload = payload;
    return message;
  }
  function post(type, payload) {
    window.parent.postMessage(envelope(type, payload), '*');
  }
  window.addEventListener('message', function (event) {
    const data = event.data;
    if (!data || data.protocol !== protocol || data.feedbackId !== feedbackId || data.type !== 'ah.feedback.init') return;
    initialized = true;
    initHandlers.forEach(function (handler) {
      handler(data.payload || {}, event);
    });
  });
  window.AhFeedback = {
    protocol,
    version,
    taskId,
    feedbackId,
    ready: function () { post('ah.feedback.ready'); },
    resize: function (payload) { post('ah.feedback.resize', payload || {}); },
    submit: function (response, annotations) {
      const payload = { response };
      if (annotations !== undefined) payload.annotations = annotations;
      post('ah.feedback.submit', payload);
    },
    cancel: function () { post('ah.feedback.cancel'); },
    log: function (level, message) { post('ah.feedback.log', { level: level || 'info', message: String(message || '') }); },
    onInit: function (handler) { if (typeof handler === 'function') initHandlers.push(handler); }
  };
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', function () { window.AhFeedback.ready(); }, { once: true });
  } else {
    window.AhFeedback.ready();
  }
  let readyAttempts = 0;
  const readyTimer = window.setInterval(function () {
    if (initialized || readyAttempts >= 20) {
      window.clearInterval(readyTimer);
      return;
    }
    readyAttempts += 1;
    window.AhFeedback.ready();
  }, 250);
}());"#;

// =============================================================================
// Type conversions between ah_rest_api_contract and ah_local_db
// =============================================================================

/// Convert contract FeedbackType to db FeedbackType
fn contract_to_db_feedback_type(
    ft: &ah_rest_api_contract::FeedbackType,
) -> ah_local_db::FeedbackType {
    match ft {
        ah_rest_api_contract::FeedbackType::Question => ah_local_db::FeedbackType::Question,
        ah_rest_api_contract::FeedbackType::Options => ah_local_db::FeedbackType::Options,
        ah_rest_api_contract::FeedbackType::Confirmation => ah_local_db::FeedbackType::Confirmation,
        ah_rest_api_contract::FeedbackType::Information => ah_local_db::FeedbackType::Information,
        ah_rest_api_contract::FeedbackType::CustomForm => ah_local_db::FeedbackType::CustomForm,
    }
}

/// Convert db FeedbackType to contract FeedbackType
fn db_to_contract_feedback_type(
    ft: &ah_local_db::FeedbackType,
) -> ah_rest_api_contract::FeedbackType {
    match ft {
        ah_local_db::FeedbackType::Question => ah_rest_api_contract::FeedbackType::Question,
        ah_local_db::FeedbackType::Options => ah_rest_api_contract::FeedbackType::Options,
        ah_local_db::FeedbackType::Confirmation => ah_rest_api_contract::FeedbackType::Confirmation,
        ah_local_db::FeedbackType::Information => ah_rest_api_contract::FeedbackType::Information,
        ah_local_db::FeedbackType::CustomForm => ah_rest_api_contract::FeedbackType::CustomForm,
    }
}

/// Convert db FeedbackStatus to contract FeedbackStatus
fn db_to_contract_status(s: &ah_local_db::FeedbackStatus) -> ah_rest_api_contract::FeedbackStatus {
    match s {
        ah_local_db::FeedbackStatus::Pending => ah_rest_api_contract::FeedbackStatus::Pending,
        ah_local_db::FeedbackStatus::Answered => ah_rest_api_contract::FeedbackStatus::Answered,
        ah_local_db::FeedbackStatus::Expired => ah_rest_api_contract::FeedbackStatus::Expired,
        ah_local_db::FeedbackStatus::Withdrawn => ah_rest_api_contract::FeedbackStatus::Withdrawn,
    }
}

// =============================================================================
// Helper functions
// =============================================================================

/// Build FeedbackLinks for a feedback request.
fn build_feedback_links(
    task_id: &str,
    feedback_id: &str,
    content_dir: &Option<String>,
    feedback_type: FeedbackType,
    attachments: Option<&[FeedbackAttachment]>,
) -> FeedbackLinks {
    let base = format!("/api/v1/tasks/{}/feedback/{}", task_id, feedback_id);
    let needs_content_link = content_dir.is_some()
        || matches!(feedback_type, FeedbackType::CustomForm)
        || attachments
            .unwrap_or_default()
            .iter()
            .any(|attachment| is_relative_attachment_src(&attachment.src));
    FeedbackLinks {
        self_link: base.clone(),
        respond: format!("{}/respond", base),
        content: needs_content_link.then(|| format!("{}/content/", base)),
    }
}

/// Convert a FeedbackRequestRecord to a FeedbackResponse.
fn record_to_response(record: &FeedbackRequestRecord) -> FeedbackResponse {
    let id_str = record.id.0.to_string();

    // Convert db options (serde_json::Value) to contract options (Vec<FeedbackOption>)
    let options = record.options.as_ref().and_then(|v| {
        serde_json::from_value::<Vec<ah_rest_api_contract::FeedbackOption>>(v.clone()).ok()
    });
    let attachments = parse_record_attachments(record);
    let feedback_type = db_to_contract_feedback_type(&record.feedback_type);
    let links = build_feedback_links(
        &record.task_id,
        &id_str,
        &record.content_dir,
        feedback_type,
        attachments.as_deref(),
    );

    FeedbackResponse {
        id: id_str,
        task_id: record.task_id.clone(),
        session_id: record.session_id.clone(),
        feedback_type,
        question: record.question.clone(),
        options,
        attachments,
        context: record.context.clone(),
        content_dir: record.content_dir.clone(),
        status: db_to_contract_status(&record.status),
        delivery_operation_id: record.delivery_operation_id.clone(),
        delivery_operation_state: record.delivery_operation_state.clone(),
        response: record.response.clone(),
        comment: record.response_comment.clone(),
        timeout: record.timeout.clone(),
        created_at: record.created_at.clone(),
        updated_at: record.updated_at.clone(),
        expires_at: record.expires_at.clone(),
        links,
    }
}

/// Parse a feedback ID string into a FeedbackRequestId.
fn parse_feedback_id(feedback_id: &str) -> ServerResult<FeedbackRequestId> {
    feedback_id
        .parse::<i64>()
        .map(FeedbackRequestId)
        .map_err(|_| ServerError::BadRequest(format!("Invalid feedback ID: '{}'", feedback_id)))
}

fn is_relative_attachment_src(src: &str) -> bool {
    !(src.starts_with("http://") || src.starts_with("https://") || src.starts_with("data:"))
}

fn serialize_optional_json<T: serde::Serialize>(
    value: Option<&T>,
    field: &str,
) -> ServerResult<Option<serde_json::Value>> {
    value
        .map(serde_json::to_value)
        .transpose()
        .map_err(|e| ServerError::Internal(format!("Failed to serialize {field}: {e}")))
}

fn parse_record_options(
    record: &FeedbackRequestRecord,
) -> Option<Vec<ah_rest_api_contract::FeedbackOption>> {
    record.options.as_ref().and_then(|value| {
        serde_json::from_value::<Vec<ah_rest_api_contract::FeedbackOption>>(value.clone()).ok()
    })
}

fn parse_record_attachments(
    record: &FeedbackRequestRecord,
) -> Option<Vec<ah_rest_api_contract::FeedbackAttachment>> {
    record.attachments.as_ref().and_then(|value| {
        serde_json::from_value::<Vec<ah_rest_api_contract::FeedbackAttachment>>(value.clone()).ok()
    })
}

fn normalize_feedback_content_path(raw_path: &str) -> ServerResult<PathBuf> {
    if raw_path.is_empty() {
        return Err(ServerError::BadRequest(
            "Feedback content path cannot be empty".to_string(),
        ));
    }
    if raw_path.len() > FEEDBACK_CONTENT_MAX_PATH_BYTES {
        return Err(ServerError::BadRequest(format!(
            "Feedback content path exceeds {FEEDBACK_CONTENT_MAX_PATH_BYTES} bytes"
        )));
    }
    if raw_path.starts_with('/') || raw_path.contains('\\') {
        return Err(ServerError::BadRequest(
            "Feedback content path must be relative and use forward slashes".to_string(),
        ));
    }

    let mut normalized = PathBuf::new();
    for component in FsPath::new(raw_path).components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_str().ok_or_else(|| {
                    ServerError::BadRequest("Feedback content path must be valid UTF-8".to_string())
                })?;
                if part.is_empty() || part == "." || part == ".." {
                    return Err(ServerError::BadRequest(
                        "Feedback content path contains an unsafe segment".to_string(),
                    ));
                }
                if !part
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
                {
                    return Err(ServerError::BadRequest(
                        "Feedback content path contains disallowed characters".to_string(),
                    ));
                }
                normalized.push(part);
            }
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(ServerError::BadRequest(
                    "Feedback content path contains an unsafe segment".to_string(),
                ));
            }
        }
    }

    if normalized.as_os_str().is_empty() {
        return Err(ServerError::BadRequest(
            "Feedback content path cannot be empty".to_string(),
        ));
    }

    Ok(normalized)
}

fn feedback_content_type(path: &FsPath) -> ServerResult<&'static str> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| {
            ServerError::UnsupportedMediaType(
                "Feedback content files must have an allowed extension".to_string(),
            )
        })?;

    match extension.as_str() {
        "html" | "htm" => Ok("text/html; charset=utf-8"),
        "js" | "mjs" => Ok("application/javascript; charset=utf-8"),
        "css" => Ok("text/css; charset=utf-8"),
        "json" => Ok("application/json; charset=utf-8"),
        "txt" => Ok("text/plain; charset=utf-8"),
        "csv" => Ok("text/csv; charset=utf-8"),
        "png" => Ok("image/png"),
        "jpg" | "jpeg" => Ok("image/jpeg"),
        "gif" => Ok("image/gif"),
        "webp" => Ok("image/webp"),
        "svg" => Ok("image/svg+xml"),
        "mp4" => Ok("video/mp4"),
        "webm" => Ok("video/webm"),
        _ => Err(ServerError::UnsupportedMediaType(format!(
            "Feedback content extension '.{extension}' is not allowed"
        ))),
    }
}

fn response_with_feedback_content_headers(
    mut response: Response,
    cache_control: &'static str,
) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(FEEDBACK_CONTENT_CSP),
    );
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));
    response
}

fn response_with_feedback_client_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static(FEEDBACK_CLIENT_CACHE_CONTROL),
    );
    headers.insert(
        HeaderName::from_static("x-ah-feedback-protocol"),
        HeaderValue::from_static(FEEDBACK_PROTOCOL),
    );
    headers.insert(
        HeaderName::from_static("x-ah-feedback-client-version"),
        HeaderValue::from_static(FEEDBACK_CLIENT_VERSION),
    );
    response
}

async fn feedback_content_root(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    feedback_id: &str,
) -> ServerResult<(FeedbackRequestRecord, PathBuf)> {
    let fid = parse_feedback_id(feedback_id)?;
    let feedback_store = FeedbackRequestStore::for_database(state.db.as_ref(), tenant_ctx);
    let record = feedback_store
        .get(fid)
        .await?
        .ok_or_else(|| ServerError::FeedbackNotFound(feedback_id.to_string()))?;

    if record.task_id != task_id {
        return Err(ServerError::FeedbackNotFound(feedback_id.to_string()));
    }

    let task_store = TaskStore::for_database(state.db.as_ref(), tenant_ctx);
    let task = task_store
        .get(&TaskId(task_id.to_string()))
        .await?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.to_string()))?;
    let workspace_path = task.workspace_path.ok_or_else(|| {
        ServerError::BadRequest("Feedback content requires a task workspace_path".to_string())
    })?;

    let root = PathBuf::from(workspace_path)
        .join(".ah")
        .join("feedback")
        .join(task_id)
        .join(feedback_id);
    Ok((record, root))
}

fn io_to_server_error(err: std::io::Error, action: &str) -> ServerError {
    if err.kind() == std::io::ErrorKind::NotFound {
        ServerError::NotFound(format!(
            "Feedback content not found while attempting to {action}"
        ))
    } else {
        ServerError::Internal(format!("Failed to {action} feedback content: {err}"))
    }
}

fn ensure_regular_file(path: &FsPath, action: &str) -> ServerResult<std::fs::Metadata> {
    let metadata = fs::symlink_metadata(path).map_err(|err| io_to_server_error(err, action))?;
    if metadata.file_type().is_symlink() {
        return Err(ServerError::Forbidden(
            "Feedback content may not be served through symlinks".to_string(),
        ));
    }
    if !metadata.is_file() {
        return Err(ServerError::NotFound(
            "Feedback content path is not a file".to_string(),
        ));
    }
    Ok(metadata)
}

fn etag_for_metadata(metadata: &std::fs::Metadata) -> String {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    format!("W/\"{}-{modified}\"", metadata.len())
}

fn last_modified_for_metadata(metadata: &std::fs::Metadata) -> Option<String> {
    metadata.modified().ok().map(|modified| {
        DateTime::<Utc>::from(modified).to_rfc3339_opts(SecondsFormat::Millis, true)
    })
}

fn content_file_metadata(
    absolute_path: &FsPath,
    relative_path: String,
    metadata: &std::fs::Metadata,
) -> ServerResult<FeedbackContentFile> {
    Ok(FeedbackContentFile {
        path: relative_path,
        size_bytes: metadata.len(),
        content_type: feedback_content_type(absolute_path)?.to_string(),
        etag: etag_for_metadata(metadata),
        last_modified: last_modified_for_metadata(metadata),
    })
}

fn relative_path_for_listing(root: &FsPath, path: &FsPath) -> ServerResult<String> {
    let relative = path.strip_prefix(root).map_err(|err| {
        ServerError::Internal(format!("Failed to compute feedback content path: {err}"))
    })?;
    let value = relative.to_str().ok_or_else(|| {
        ServerError::BadRequest("Feedback content path must be valid UTF-8".to_string())
    })?;
    Ok(value.replace(std::path::MAIN_SEPARATOR, "/"))
}

fn list_content_files(root: &FsPath) -> ServerResult<(Vec<FeedbackContentFile>, u64)> {
    if !root.exists() {
        return Ok((Vec::new(), 0));
    }

    fn visit(
        root: &FsPath,
        dir: &FsPath,
        items: &mut Vec<FeedbackContentFile>,
        total_size: &mut u64,
    ) -> ServerResult<()> {
        let entries = fs::read_dir(dir).map_err(|err| io_to_server_error(err, "list"))?;
        for entry in entries {
            let entry = entry.map_err(|err| io_to_server_error(err, "list"))?;
            let path = entry.path();
            let metadata =
                fs::symlink_metadata(&path).map_err(|err| io_to_server_error(err, "list"))?;
            if metadata.file_type().is_symlink() {
                return Err(ServerError::Forbidden(
                    "Feedback content directories may not contain symlinks".to_string(),
                ));
            }
            if metadata.is_dir() {
                visit(root, &path, items, total_size)?;
            } else if metadata.is_file() {
                *total_size = total_size.saturating_add(metadata.len());
                let relative_path = relative_path_for_listing(root, &path)?;
                items.push(content_file_metadata(&path, relative_path, &metadata)?);
            }
        }
        Ok(())
    }

    let mut items = Vec::new();
    let mut total_size = 0;
    visit(root, root, &mut items, &mut total_size)?;
    items.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((items, total_size))
}

fn directory_total_size(root: &FsPath) -> ServerResult<u64> {
    let (_, total_size) = list_content_files(root)?;
    Ok(total_size)
}

fn content_list_response(
    task_id: &str,
    feedback_id: &str,
    root: &FsPath,
) -> ServerResult<FeedbackContentListResponse> {
    let (items, total_size_bytes) = list_content_files(root)?;
    let total = items.len();
    Ok(FeedbackContentListResponse {
        feedback_id: feedback_id.to_string(),
        task_id: task_id.to_string(),
        items,
        total,
        total_size_bytes,
    })
}

fn content_file_path(root: &FsPath, raw_path: &str) -> ServerResult<(PathBuf, PathBuf)> {
    let relative_path = normalize_feedback_content_path(raw_path)?;
    let absolute_path = root.join(&relative_path);
    Ok((relative_path, absolute_path))
}

fn feedback_response_event(
    record: &FeedbackRequestRecord,
    response: &serde_json::Value,
    comment: Option<&str>,
) -> SessionEvent {
    let payload = serde_json::json!({
        "event": "feedback_responded",
        "taskId": record.task_id,
        "feedbackId": record.id.0.to_string(),
        "type": db_to_contract_feedback_type(&record.feedback_type),
        "response": response,
        "comment": comment,
    });
    SessionEvent::log(
        SessionLogLevel::Info,
        payload.to_string(),
        None,
        Utc::now().timestamp_millis() as u64,
    )
}

fn compose_feedback_message(response: &serde_json::Value, comment: Option<&str>) -> String {
    // Compose a plain-text reply: the answer (string answers verbatim, richer
    // payloads as compact JSON) plus any free-text comment.
    let answer = match response {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    match comment {
        Some(c) if !c.trim().is_empty() => format!("{answer}\n\n{c}"),
        _ => answer,
    }
}

// =============================================================================
// Feedback Endpoints
// =============================================================================

/// Create a feedback request for a task.
///
/// POST /api/v1/tasks/{id}/feedback
pub async fn create_feedback_for_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(request): Json<CreateFeedbackRequest>,
) -> ServerResult<Json<CreateFeedbackResponse>> {
    request.validate_contract().map_err(ServerError::BadRequest)?;

    // Convert options from Vec<FeedbackOption> to serde_json::Value
    let options_json = serialize_optional_json(request.options.as_ref(), "options")?;
    let attachments_json = serialize_optional_json(request.attachments.as_ref(), "attachments")?;

    let params = CreateFeedbackRequestParams {
        task_id: task_id.clone(),
        feedback_type: contract_to_db_feedback_type(&request.feedback_type),
        question: request.question.clone(),
        options: options_json,
        attachments: attachments_json,
        context: request.context.clone(),
        session_id: request.session_id.clone(),
        content_dir: request.content_dir.clone(),
        timeout: request.timeout.clone(),
        expires_at: request.expires_at.clone(),
    };

    let store = FeedbackRequestStore::for_database(state.db.as_ref(), &tenant_ctx);
    let record = store.create(&params).await?;

    let id_str = record.id.0.to_string();
    let attachments = request.attachments.as_deref();
    let links = build_feedback_links(
        &task_id,
        &id_str,
        &record.content_dir,
        request.feedback_type,
        attachments,
    );

    Ok(Json(CreateFeedbackResponse {
        id: id_str,
        task_id,
        status: db_to_contract_status(&record.status),
        links,
    }))
}

/// List feedback requests for a task.
///
/// GET /api/v1/tasks/{id}/feedback
pub async fn list_feedback_for_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Query(filters): Query<FeedbackFilterQuery>,
) -> ServerResult<Json<FeedbackListResponse>> {
    let store = FeedbackRequestStore::for_database(state.db.as_ref(), &tenant_ctx);

    // Parse filter status and feedback_type strings into db enum types
    let status_filter = filters
        .status
        .as_ref()
        .and_then(|s| s.parse::<ah_local_db::FeedbackStatus>().ok());

    let type_filter = filters
        .feedback_type
        .as_ref()
        .and_then(|s| s.parse::<ah_local_db::FeedbackType>().ok());

    let filter = FeedbackRequestFilter {
        task_id: Some(task_id.clone()),
        status: status_filter,
        feedback_type: type_filter,
        session_id: filters.session_id.clone(),
        limit: filters.limit,
        offset: filters.offset,
    };

    let records = store.list(&filter).await?;
    let total = records.len() as i64;
    let items: Vec<FeedbackResponse> = records.iter().map(record_to_response).collect();

    Ok(Json(FeedbackListResponse {
        task_id,
        items,
        total,
    }))
}

/// Get a specific feedback request.
///
/// GET /api/v1/tasks/{id}/feedback/{fid}
pub async fn get_feedback(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
) -> ServerResult<Json<FeedbackResponse>> {
    let fid = parse_feedback_id(&feedback_id)?;
    let store = FeedbackRequestStore::for_database(state.db.as_ref(), &tenant_ctx);

    let record = store
        .get(fid)
        .await?
        .ok_or_else(|| ServerError::FeedbackNotFound(feedback_id.clone()))?;

    // Verify the feedback belongs to the specified task
    if record.task_id != task_id {
        return Err(ServerError::FeedbackNotFound(feedback_id));
    }

    Ok(Json(record_to_response(&record)))
}

/// Respond to a feedback request.
///
/// POST /api/v1/tasks/{id}/feedback/{fid}/respond
///
/// `specs/REST-Service/API.md` admits `409 Conflict` here only for a request
/// that is already `answered`, `expired` or `withdrawn` (or for a different
/// answer to one of those), so a *pending* request must never be refused
/// because of how its session happens to be running. A session-bound answer is
/// therefore `answered` when the durable operation reaches `delivered` and
/// `pending` while it is still reserved — including for a `Live` session whose
/// one-turn launcher registered no structured-prompt consumer, where the
/// pending request consumes its own answer
/// (`crate::session_delivery::RestSessionInbox::send_via`). Leaving it
/// `pending` there would deadlock the requesting agent, which
/// `specs/Agent-Feedback.md` has blocking on this very row.
pub async fn respond_to_feedback(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(authenticated): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
    Json(request): Json<RespondToFeedbackRequest>,
) -> ServerResult<Json<RespondToFeedbackResponse>> {
    let fid = parse_feedback_id(&feedback_id)?;
    let store = FeedbackRequestStore::for_database(state.db.as_ref(), &tenant_ctx);

    // Verify the feedback exists and belongs to this task
    let existing = store
        .get(fid)
        .await?
        .ok_or_else(|| ServerError::FeedbackNotFound(feedback_id.clone()))?;

    if existing.task_id != task_id {
        return Err(ServerError::FeedbackNotFound(feedback_id));
    }

    let feedback_type = db_to_contract_feedback_type(&existing.feedback_type);
    let options = parse_record_options(&existing);
    request
        .validate_for_feedback(feedback_type, options.as_deref())
        .map_err(ServerError::BadRequest)?;

    // Annotations (`response.annotations`) are resolved against the request
    // they answer before anything is persisted or delivered: every mark must
    // name an annotatable attachment the agent actually offered, and is
    // stamped with the option that owns it so a variant comparison arrives
    // attributed per candidate (specs/Agent-Feedback.md § "Annotations").
    // Resolution is deterministic, so the exact-replay comparison below sees
    // the same normalized payload on a retry.
    let attachments = parse_record_attachments(&existing);
    let response_payload = request
        .resolve_annotations(attachments.as_deref(), options.as_deref())
        .map_err(ServerError::BadRequest)?;
    let comment = request.comment.clone();
    let responder_user_id = authenticated
        .user_id
        .clone()
        .or_else(|| principal.0.as_ref().map(|claims| claims.sub.clone()));

    // A lost success response is safe to retry, but only with the exact
    // source decision that was atomically finalized. A different answer,
    // comment, or authenticated responder is a real conflict.
    if !existing.is_pending() {
        if existing.status == ah_local_db::FeedbackStatus::Answered
            && existing.response.as_ref() == Some(&response_payload)
            && existing.response_comment == comment
            && existing.responder_user_id == responder_user_id
        {
            return Ok(Json(RespondToFeedbackResponse {
                id: existing.id.0.to_string(),
                task_id: existing.task_id,
                status: db_to_contract_status(&existing.status),
                delivery_operation_id: existing.delivery_operation_id,
                delivery_operation_state: Some("delivered".to_string()),
                message: Some("Feedback response was already delivered".to_string()),
                response: response_payload,
                comment,
            }));
        }
        return Err(ServerError::Conflict(format!(
            "Cannot respond to feedback request in '{}' status with different input",
            existing.status
        )));
    }

    let Some(session_id) = existing.session_id.as_deref() else {
        let record = store
            .respond(
                fid,
                response_payload.clone(),
                comment.clone(),
                responder_user_id,
            )
            .await?;
        return Ok(Json(RespondToFeedbackResponse {
            id: record.id.0.to_string(),
            task_id: record.task_id,
            status: db_to_contract_status(&record.status),
            delivery_operation_id: None,
            delivery_operation_state: None,
            message: Some("Feedback response recorded successfully".to_string()),
            response: response_payload,
            comment,
        }));
    };

    // Authorize the bound session independently of the feedback row. This
    // prevents a malformed or legacy cross-tenant session reference from
    // turning the response endpoint into a delivery confused deputy.
    let session =
        crate::handlers::sessions::require_tenant_session(&state, &tenant_ctx, session_id).await?;
    // The durable inbox is a *precondition* of session-bound delivery, not a
    // post-hoc lookup. Resolving it only after `deliver_feedback_response` had
    // already failed meant this check's `?` fired first and replaced the real
    // delivery error with an unrelated one, so the HTTP surface reported a
    // cause that was not the cause. Fail closed here, before any transport is
    // attempted.
    let delivery_store = state
        .session_store
        .session_delivery_store(tenant_ctx.org_id().as_str())
        .ok_or_else(|| {
        ServerError::NotImplemented(
            "session feedback delivery requires the durable inbox".to_string(),
        )
    })?;
    let response_json = serde_json::to_string(&response_payload)
        .map_err(|error| ServerError::Internal(format!("failed to serialize response: {error}")))?;
    let message = compose_feedback_message(&response_payload, comment.as_deref());
    let response_event = feedback_response_event(&existing, &response_payload, comment.as_deref());
    let delivery = crate::session_delivery::deliver_feedback_response(
        state.session_store.clone(),
        state.task_controller.clone(),
        crate::session_delivery::FeedbackResponseRequest {
            session_id,
            liveness_status: session.session.status,
            message: &message,
            response_event,
            feedback_id: existing.id.0,
            response_json: response_json.clone(),
            response_comment: comment.clone(),
            responder_user_id: responder_user_id.clone(),
        },
    )
    .await;
    let operation_id = ah_local_db::stable_session_delivery_operation_id(
        tenant_ctx.org_id().as_str(),
        session_id,
        "feedback",
        &existing.id.0.to_string(),
    );
    let stored = delivery_store
        .get_for_session(&operation_id, session_id, tenant_ctx.org_id().as_str())
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    let Some(operation) = stored else {
        // No durable operation exists, so nothing was reserved and nothing was
        // sent. Surface why delivery failed instead of inventing a
        // "disappeared" internal error that hides the real diagnosis.
        return Err(match delivery {
            Err(error) => error,
            Ok(_) => ServerError::Internal(
                "feedback delivery reported success without reserving a durable operation".into(),
            ),
        });
    };
    let exact_operation = operation.message == message
        && matches!(
            &operation.completion,
            SessionDeliveryCompletion::Feedback {
                feedback_id,
                response_json: durable_response,
                response_comment,
                responder_user_id: durable_responder,
            } if *feedback_id == existing.id.0
                && durable_response == &response_json
                && response_comment == &comment
                && durable_responder == &responder_user_id
        );
    match delivery {
        Ok(_outcome) => {}
        Err(_error)
            if exact_operation
                && matches!(
                    operation.state,
                    SessionDeliveryState::Claimed
                        | SessionDeliveryState::InFlight
                        | SessionDeliveryState::Acknowledged
                        | SessionDeliveryState::Delivered
                ) =>
        {
            // A concurrent exact responder owns the live claim. Its immutable
            // operation is accepted; report the durable state instead of a
            // spurious conflict while it may still finish successfully.
        }
        Err(error) => return Err(error),
    }
    // A queued materializer may win the race and finalize between `deliver`
    // and this read. Report the committed durable state, never a stale routing
    // observation which says Pending beside a Delivered operation.
    let finalized = operation.state == SessionDeliveryState::Delivered;

    Ok(Json(RespondToFeedbackResponse {
        id: existing.id.0.to_string(),
        task_id: existing.task_id,
        status: if finalized {
            ah_rest_api_contract::FeedbackStatus::Answered
        } else {
            ah_rest_api_contract::FeedbackStatus::Pending
        },
        delivery_operation_id: Some(operation_id),
        delivery_operation_state: Some(operation.state.as_str().to_string()),
        message: Some(if finalized {
            "Feedback response delivered and recorded successfully".to_string()
        } else if operation.state == SessionDeliveryState::Pending {
            "Feedback response queued for the active session materializer".to_string()
        } else {
            format!(
                "Feedback response accepted; durable delivery is {}",
                operation.state.as_str()
            )
        }),
        response: response_payload,
        comment,
    }))
}

/// Withdraw a feedback request.
///
/// DELETE /api/v1/tasks/{id}/feedback/{fid}
pub async fn withdraw_feedback(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
) -> ServerResult<Json<WithdrawFeedbackResponse>> {
    let fid = parse_feedback_id(&feedback_id)?;
    let store = FeedbackRequestStore::for_database(state.db.as_ref(), &tenant_ctx);

    // Verify the feedback exists and belongs to this task
    let existing = store
        .get(fid)
        .await?
        .ok_or_else(|| ServerError::FeedbackNotFound(feedback_id.clone()))?;

    if existing.task_id != task_id {
        return Err(ServerError::FeedbackNotFound(feedback_id));
    }

    if existing.is_terminal() {
        return Err(ServerError::BadRequest(format!(
            "Cannot withdraw feedback request in '{}' status",
            existing.status
        )));
    }

    let record = store.withdraw(fid).await?;

    Ok(Json(WithdrawFeedbackResponse {
        id: record.id.0.to_string(),
        task_id: record.task_id,
        status: db_to_contract_status(&record.status),
        message: Some("Feedback request withdrawn successfully".to_string()),
    }))
}

/// List files in a feedback content directory.
///
/// GET /api/v1/tasks/{id}/feedback/{fid}/content
pub async fn list_feedback_content(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
) -> ServerResult<Response> {
    let (_record, root) =
        feedback_content_root(&state, &tenant_ctx, &task_id, &feedback_id).await?;
    let list = content_list_response_blocking(task_id, feedback_id, root).await?;
    let response = Json(list).into_response();
    Ok(response_with_feedback_content_headers(
        response,
        FEEDBACK_CONTENT_CACHE_CONTROL,
    ))
}

/// Run the blocking directory walk for [`content_list_response`] on a blocking
/// thread so the async worker is not stalled.
async fn content_list_response_blocking(
    task_id: String,
    feedback_id: String,
    root: PathBuf,
) -> ServerResult<FeedbackContentListResponse> {
    tokio::task::spawn_blocking(move || content_list_response(&task_id, &feedback_id, &root))
        .await
        .map_err(|err| {
            ServerError::Internal(format!("feedback content listing task failed: {err}"))
        })?
}

/// Serve either the custom-form index.html or the JSON file list.
///
/// GET /api/v1/tasks/{id}/feedback/{fid}/content/
pub async fn serve_feedback_content_index(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    let (_record, root) =
        feedback_content_root(&state, &tenant_ctx, &task_id, &feedback_id).await?;
    let accept = headers.get(ACCEPT).and_then(|value| value.to_str().ok()).unwrap_or_default();
    if accept.contains("application/json") {
        let list = content_list_response_blocking(task_id, feedback_id, root).await?;
        let response = Json(list).into_response();
        return Ok(response_with_feedback_content_headers(
            response,
            FEEDBACK_CONTENT_CACHE_CONTROL,
        ));
    }

    serve_feedback_content_path_blocking(headers, root, "index.html".to_string()).await
}

/// Serve one feedback content file.
///
/// GET /api/v1/tasks/{id}/feedback/{fid}/content/*path
pub async fn serve_feedback_content(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, feedback_id, path)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    let (_record, root) =
        feedback_content_root(&state, &tenant_ctx, &task_id, &feedback_id).await?;
    serve_feedback_content_path_blocking(headers, root, path).await
}

/// Run the blocking stat + read for [`serve_feedback_content_path`] on a
/// blocking thread so the async worker is not stalled.
async fn serve_feedback_content_path_blocking(
    headers: HeaderMap,
    root: PathBuf,
    raw_path: String,
) -> ServerResult<Response> {
    tokio::task::spawn_blocking(move || serve_feedback_content_path(&headers, &root, &raw_path))
        .await
        .map_err(|err| {
            ServerError::Internal(format!("feedback content serve task failed: {err}"))
        })?
}

fn serve_feedback_content_path(
    headers: &HeaderMap,
    root: &FsPath,
    raw_path: &str,
) -> ServerResult<Response> {
    let (_relative_path, absolute_path) = content_file_path(root, raw_path)?;
    let metadata = ensure_regular_file(&absolute_path, "serve")?;
    if metadata.len() > FEEDBACK_CONTENT_FILE_LIMIT_BYTES {
        return Err(ServerError::PayloadTooLarge(format!(
            "Feedback content file exceeds {} bytes",
            FEEDBACK_CONTENT_FILE_LIMIT_BYTES
        )));
    }
    let content_type = feedback_content_type(&absolute_path)?;
    let bytes = fs::read(&absolute_path).map_err(|err| io_to_server_error(err, "serve"))?;
    let response = raw_file_response(
        headers,
        bytes,
        content_type,
        metadata.len(),
        &[("etag", etag_for_metadata(&metadata))],
    )?;
    Ok(response_with_feedback_content_headers(
        response,
        FEEDBACK_CONTENT_CACHE_CONTROL,
    ))
}

/// Store or replace one feedback content file.
///
/// PUT /api/v1/tasks/{id}/feedback/{fid}/content/*path
pub async fn put_feedback_content(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, feedback_id, path)): Path<(String, String, String)>,
    body: Bytes,
) -> ServerResult<Json<FeedbackContentPutResponse>> {
    let (_record, root) =
        feedback_content_root(&state, &tenant_ctx, &task_id, &feedback_id).await?;
    let (relative_path, absolute_path) = content_file_path(&root, &path)?;
    feedback_content_type(&absolute_path)?;

    let body_len = body.len() as u64;
    if body_len > FEEDBACK_CONTENT_FILE_LIMIT_BYTES {
        return Err(ServerError::PayloadTooLarge(format!(
            "Feedback content file exceeds {} bytes",
            FEEDBACK_CONTENT_FILE_LIMIT_BYTES
        )));
    }

    // The pre-write symlink checks, total-size walk, directory creation, write,
    // and re-stat are all blocking fs I/O. Run them on a blocking thread so the
    // async worker is not stalled.
    let relative_label = relative_path.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/");
    let file = tokio::task::spawn_blocking(move || {
        if let Ok(existing_metadata) = fs::symlink_metadata(&absolute_path) {
            if existing_metadata.file_type().is_symlink() {
                return Err(ServerError::Forbidden(
                    "Feedback content may not overwrite symlinks".to_string(),
                ));
            }
            if !existing_metadata.is_file() {
                return Err(ServerError::BadRequest(
                    "Feedback content path must target a file".to_string(),
                ));
            }
        }

        let previous_size = fs::symlink_metadata(&absolute_path)
            .ok()
            .filter(|metadata| metadata.is_file())
            .map(|metadata| metadata.len())
            .unwrap_or_default();
        let projected_total = directory_total_size(&root)?
            .saturating_sub(previous_size)
            .saturating_add(body_len);
        if projected_total > FEEDBACK_CONTENT_TOTAL_LIMIT_BYTES {
            return Err(ServerError::PayloadTooLarge(format!(
                "Feedback content directory exceeds {} bytes",
                FEEDBACK_CONTENT_TOTAL_LIMIT_BYTES
            )));
        }

        if let Some(parent) = absolute_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| io_to_server_error(err, "create directory for"))?;
        }
        fs::write(&absolute_path, &body).map_err(|err| io_to_server_error(err, "write"))?;
        let metadata = ensure_regular_file(&absolute_path, "stat")?;
        content_file_metadata(&absolute_path, relative_label, &metadata)
    })
    .await
    .map_err(|err| ServerError::Internal(format!("feedback content write task failed: {err}")))??;

    Ok(Json(FeedbackContentPutResponse { file }))
}

/// Delete one feedback content file.
///
/// DELETE /api/v1/tasks/{id}/feedback/{fid}/content/*path
pub async fn delete_feedback_content(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, feedback_id, path)): Path<(String, String, String)>,
) -> ServerResult<StatusCode> {
    let (_record, root) =
        feedback_content_root(&state, &tenant_ctx, &task_id, &feedback_id).await?;
    let (_relative_path, absolute_path) = content_file_path(&root, &path)?;
    // The stat + unlink are blocking fs I/O; run them on a blocking thread so
    // the async worker is not stalled.
    tokio::task::spawn_blocking(move || {
        let _metadata = ensure_regular_file(&absolute_path, "delete")?;
        fs::remove_file(&absolute_path).map_err(|err| io_to_server_error(err, "delete"))
    })
    .await
    .map_err(|err| {
        ServerError::Internal(format!("feedback content delete task failed: {err}"))
    })??;
    Ok(StatusCode::NO_CONTENT)
}

/// Serve the stable versioned helper used by custom feedback forms.
///
/// GET /api/v1/feedback-client.js
pub async fn serve_feedback_client_js() -> Response<Body> {
    let response = (
        StatusCode::OK,
        Body::from(FEEDBACK_CLIENT_JS.as_bytes().to_vec()),
    )
        .into_response();
    response_with_feedback_client_headers(response)
}
