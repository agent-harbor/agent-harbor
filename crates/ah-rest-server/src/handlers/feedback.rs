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
//! - PUT /api/v1/tasks/{id}/feedback/{fid}/exploration - Record the speculative
//!   exploration of the request's candidate answers
//! - PATCH /api/v1/tasks/{id}/feedback/{fid}/tags and
//!   PATCH /api/v1/sessions/{id}/feedback/{request}/tags - Change the request's tags
//!   (`specs/Agent-Feedback.md` § Tags, AFB-REQ8)
//! - GET /api/v1/tasks/{id}/feedback/{fid}/content - List feedback content
//! - GET/PUT/DELETE /api/v1/tasks/{id}/feedback/{fid}/content/*path - Manage feedback content
//! - GET /api/v1/feedback-client.js - Serve custom-form iframe helper
//! - GET /api/v1/feedback-kit.css, /api/v1/feedback-kit.md - Serve the feedback kit
//! - GET /api/v1/feedback-deliveries?channel= - A surface's feedback feed
//!
//! Every request is delivered on the channel its task arrived on, and its
//! delivery is retracted when it is withdrawn; see [`crate::feedback_channels`].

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
    FeedbackContentListResponse, FeedbackContentPutResponse, FeedbackDeliveryFeed,
    FeedbackDeliveryFeedItem, FeedbackDeliveryFeedQuery, FeedbackDeliveryState,
    FeedbackExploration, FeedbackFilterQuery, FeedbackLinks, FeedbackListResponse,
    FeedbackReframes, FeedbackResponse, FeedbackType, RespondToFeedbackRequest,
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
/// The helper and the kit live at fixed, unversioned URLs and change with the
/// server (the kit extended the 1.0.0 helper in place), so a browser
/// revalidates them rather than keeping a year-old copy as `immutable`.
const FEEDBACK_CLIENT_CACHE_CONTROL: &str = "public, no-cache";
const FEEDBACK_CLIENT_VERSION: &str = "1.0.0";
const FEEDBACK_PROTOCOL: &str = "ah.feedback.v1";

/// The custom-form helper and the feedback kit (specs/Agent-Feedback.md § The
/// feedback kit): one copy each, in assets/feedback-kit/, which the WebUI's
/// mock server and Storybook stand-ins serve too.
const FEEDBACK_CLIENT_JS: &str = include_str!("../../../../assets/feedback-kit/feedback-client.js");
const FEEDBACK_KIT_CSS: &str = include_str!("../../../../assets/feedback-kit/feedback-kit.css");
const FEEDBACK_KIT_MD: &str = include_str!("../../../../assets/feedback-kit/feedback-kit.md");

// =============================================================================
// Type conversions between ah_rest_api_contract and ah_local_db
// =============================================================================

/// Convert contract FeedbackType to db FeedbackType
pub(crate) fn contract_to_db_feedback_type(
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
pub(crate) fn db_to_contract_feedback_type(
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
pub(crate) fn record_to_response(record: &FeedbackRequestRecord) -> FeedbackResponse {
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
        questions: parse_record_questions(record),
        attachments,
        context: record.context.clone(),
        content_dir: record.content_dir.clone(),
        status: db_to_contract_status(&record.status),
        delivery_operation_id: record.delivery_operation_id.clone(),
        delivery_operation_state: record.delivery_operation_state.clone(),
        response: record.response.clone(),
        comment: record.response_comment.clone(),
        responded_by: record.responder_user_id.clone(),
        timeout: record.timeout.clone(),
        created_at: record.created_at.clone(),
        updated_at: record.updated_at.clone(),
        expires_at: record.expires_at.clone(),
        links,
        origin: crate::feedback_channels::recorded_origin(record),
        delivery: crate::feedback_channels::recorded_delivery(record),
        exploration: recorded_exploration(record),
        reframes: recorded_reframes(record),
        tags: record.tags.clone(),
    }
}

/// The item a request reframes, as its creator sent it, read back as the
/// wire type; absent, like the other JSON columns, when it does not parse.
fn recorded_reframes(record: &FeedbackRequestRecord) -> Option<FeedbackReframes> {
    record
        .reframes
        .as_ref()
        .and_then(|value| serde_json::from_value(value.clone()).ok())
}

/// The exploration stored on a request, read back as the wire type.
///
/// Every stored record was validated against the contract when it was
/// written, so a row that no longer parses is a stored defect, not a client
/// error; it is reported as absent rather than failing the whole read, the
/// same way the other JSON columns of this row are read.
fn recorded_exploration(record: &FeedbackRequestRecord) -> Option<FeedbackExploration> {
    record
        .exploration
        .as_ref()
        .and_then(|value| serde_json::from_value(value.clone()).ok())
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

/// The related questions recorded on a request (`specs/Agent-Feedback.md`
/// § "Related options"); `None` on a request that asks none.
pub(crate) fn parse_record_questions(
    record: &FeedbackRequestRecord,
) -> Option<Vec<ah_rest_api_contract::FeedbackQuestion>> {
    record.questions.as_ref().and_then(|value| {
        serde_json::from_value::<Vec<ah_rest_api_contract::FeedbackQuestion>>(value.clone()).ok()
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

fn response_with_feedback_client_headers(response: Response) -> Response {
    response_with_feedback_kit_headers(response, "application/javascript; charset=utf-8")
}

/// The headers of the helper and of each file of the feedback kit.
fn response_with_feedback_kit_headers(
    mut response: Response,
    content_type: &'static str,
) -> Response {
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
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

/// Where a feedback request's content lives.
///
/// Agent-Feedback § "Two ways to populate the directory": an agent that shares
/// this server's filesystem writes into its workspace's
/// `.ah/feedback/{taskId}/{feedbackId}/`, and a remote agent uploads with
/// `PUT .../content/{path}`. Delivery must not depend on where the session
/// runs (`specs/Communication-Channels.md` § "Remote sessions"), so when the
/// asking session is on another executor — or the task has no workspace on
/// this server at all — uploads go to a server-held store instead of a path
/// that only means something on the executor, and files the agent wrote in
/// its own workspace there are read through the executor.
struct FeedbackContentLocation {
    /// Directory on this server's filesystem that holds the content.
    root: PathBuf,
    /// The asking session, when it runs on another executor. Files missing
    /// from `root` are read from that session's workspace.
    remote_session_id: Option<String>,
    /// The remote request a relayed (mirrored) request stands for. Files
    /// missing from `root` are read from that request on the server the task
    /// was handed off to (`crate::feedback_relay`).
    relayed: Option<crate::feedback_relay::RelayedFeedback>,
}

/// The server-held feedback content store: beside the server's SQLite
/// database, or beside its recordings when the database is not a file.
fn server_feedback_content_store(state: &AppState) -> ServerResult<PathBuf> {
    let configured = state.config.database_path.trim();
    let database_file = configured
        .strip_prefix("sqlite://")
        .or_else(|| configured.strip_prefix("sqlite:"))
        .unwrap_or(configured);
    let is_file = !database_file.is_empty()
        && database_file != ":memory:"
        && !database_file.contains("://")
        && !database_file.starts_with("postgres");
    if is_file {
        if let Some(parent) = FsPath::new(database_file).parent() {
            if !parent.as_os_str().is_empty() {
                return Ok(parent.join("feedback-content"));
            }
        }
    }
    if let Some(recordings) = state.config.recordings_dir.as_ref() {
        return Ok(recordings
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(|parent| parent.join("feedback-content"))
            .unwrap_or_else(|| recordings.join("feedback-content")));
    }
    Err(ServerError::NotImplemented(
        "feedback content for a session without a workspace on this server needs a persistent \
         server data directory (a file database_path or recordings_dir)"
            .to_string(),
    ))
}

/// The asking session's id when it is routed to another executor.
async fn remote_feedback_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    record: &FeedbackRequestRecord,
) -> Option<String> {
    let session_id = record.session_id.as_deref()?;
    state.executor_session_router.as_ref()?;
    // The router's legacy fallback trusts its caller to have established
    // ownership; a feedback row's session id is agent-supplied, so check it.
    crate::handlers::sessions::require_tenant_session_row(state, tenant_ctx, session_id)
        .await
        .ok()?;
    match crate::handlers::sessions::route_verified_session(state, tenant_ctx, session_id).await? {
        crate::executor_routing::ExecutorRoute::Executor { .. } => Some(session_id.to_string()),
        crate::executor_routing::ExecutorRoute::Local => None,
    }
}

async fn feedback_content_root(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    feedback_id: &str,
) -> ServerResult<(FeedbackRequestRecord, FeedbackContentLocation)> {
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
    let remote_session_id = remote_feedback_session(state, tenant_ctx, &record).await;
    let relayed = crate::feedback_relay::RelayedFeedback::of_record(&record);
    let base = match (&remote_session_id, task.workspace_path) {
        // A relayed request's content lives on the hand-off target, never in
        // the source workspace here. A hosted task's workspace path names a
        // directory on its executor, never one on this server, so a hosted
        // deployment keeps the content in the server's own per-org store.
        (None, Some(workspace_path))
            if relayed.is_none()
                && crate::hosted_placement::local_execution_allowed(&state.config) =>
        {
            PathBuf::from(workspace_path).join(".ah").join("feedback")
        }
        _ => server_feedback_content_store(state)?.join(tenant_ctx.org_id().as_str()),
    };
    let root = base.join(task_id).join(feedback_id);
    Ok((
        record,
        FeedbackContentLocation {
            root,
            remote_session_id,
            relayed,
        },
    ))
}

/// Serve a content file the agent wrote in its own workspace on another
/// executor, through that executor (`ReadSessionFile`).
///
/// The content type comes from this server's trusted extension table, never
/// from the executor, and the same CSP applies as for local content.
async fn serve_remote_feedback_content(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    task_id: &str,
    feedback_id: &str,
    raw_path: &str,
    headers: &HeaderMap,
) -> ServerResult<Response> {
    let relative = normalize_feedback_content_path(raw_path)?;
    let content_type = feedback_content_type(&relative)?;
    let route = crate::handlers::sessions::route_verified_session(state, tenant_ctx, session_id)
        .await
        .ok_or_else(|| ServerError::NotFound("Feedback content not found".to_string()))?;
    let scope = crate::executor_presence::PresenceScope::for_request(
        state.config.deployment_mode,
        tenant_ctx.org_id().as_str(),
    );
    let Some(crate::executor_routing::DispatchDecision::Dispatch {
        executor_id,
        executor_session_id,
        client,
    }) = crate::handlers::sessions::resolve_session_file_dispatch(state, &route, &scope).await?
    else {
        return Err(ServerError::NotFound(
            "Feedback content not found".to_string(),
        ));
    };
    let workspace_relative = format!(
        ".ah/feedback/{task_id}/{feedback_id}/{}",
        relative.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/")
    );
    let payload = client
        .read_session_file(executor_session_id, workspace_relative)
        .await
        .map_err(|error| {
            crate::handlers::sessions::map_pull_error("read_session_file", &executor_id, error)
        })?;
    if payload.size_bytes > FEEDBACK_CONTENT_FILE_LIMIT_BYTES {
        return Err(ServerError::PayloadTooLarge(format!(
            "Feedback content file exceeds {FEEDBACK_CONTENT_FILE_LIMIT_BYTES} bytes"
        )));
    }
    use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
    let bytes = B64.decode(&payload.bytes_b64).map_err(|error| {
        ServerError::Internal(format!(
            "executor {executor_id} returned non-base64 feedback content: {error}"
        ))
    })?;
    if bytes.len() as u64 > FEEDBACK_CONTENT_FILE_LIMIT_BYTES {
        return Err(ServerError::PayloadTooLarge(format!(
            "Feedback content file exceeds {FEEDBACK_CONTENT_FILE_LIMIT_BYTES} bytes"
        )));
    }
    let size = bytes.len() as u64;
    let etag = format!("W/\"{size}-{}\"", payload.snapshot_id);
    let response = raw_file_response(headers, bytes, content_type, size, &[("etag", etag)])?;
    Ok(response_with_feedback_content_headers(
        response,
        FEEDBACK_CONTENT_CACHE_CONTROL,
    ))
}

/// Serve a content file of a relayed request, read from the request it mirrors
/// on the server the task was handed off to.
///
/// As for an executor's file, the content type comes from this server's
/// trusted extension table and the same CSP applies: the remote server's
/// headers are not forwarded.
async fn serve_relayed_feedback_content(
    state: &AppState,
    relayed: &crate::feedback_relay::RelayedFeedback,
    raw_path: &str,
    headers: &HeaderMap,
) -> ServerResult<Response> {
    let relative = normalize_feedback_content_path(raw_path)?;
    let content_type = feedback_content_type(&relative)?;
    let controller = state.task_controller.as_ref().ok_or_else(|| {
        ServerError::ServiceUnavailable(
            "relayed feedback content needs the task executor that made the hand-off".to_string(),
        )
    })?;
    let path = relative.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/");
    let bytes = controller
        .read_relayed_feedback_content(relayed, &path)
        .await
        .map_err(crate::feedback_relay::RemoteFeedbackError::into_server_error)?
        .ok_or_else(|| ServerError::NotFound("Feedback content not found".to_string()))?;
    if bytes.len() as u64 > FEEDBACK_CONTENT_FILE_LIMIT_BYTES {
        return Err(ServerError::PayloadTooLarge(format!(
            "Feedback content file exceeds {FEEDBACK_CONTENT_FILE_LIMIT_BYTES} bytes"
        )));
    }
    let size = bytes.len() as u64;
    let digest = {
        use sha2::{Digest, Sha256};
        let hash = Sha256::digest(&bytes);
        hash.iter().take(8).map(|byte| format!("{byte:02x}")).collect::<String>()
    };
    let etag = format!("W/\"{size}-{digest}\"");
    let response = raw_file_response(headers, bytes, content_type, size, &[("etag", etag)])?;
    Ok(response_with_feedback_content_headers(
        response,
        FEEDBACK_CONTENT_CACHE_CONTROL,
    ))
}

/// Serve `raw_path` from the request's content: the local root first, then,
/// for a session on another executor, that session's workspace.
async fn serve_feedback_content_from(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    feedback_id: &str,
    location: FeedbackContentLocation,
    raw_path: String,
    headers: HeaderMap,
) -> ServerResult<Response> {
    let local = serve_feedback_content_path_blocking(
        headers.clone(),
        location.root.clone(),
        raw_path.clone(),
    )
    .await;
    match (local, location.remote_session_id, location.relayed) {
        (Err(ServerError::NotFound(_)), _, Some(relayed)) => {
            serve_relayed_feedback_content(state, &relayed, &raw_path, &headers).await
        }
        (Err(ServerError::NotFound(_)), Some(session_id), None) => {
            serve_remote_feedback_content(
                state,
                tenant_ctx,
                &session_id,
                task_id,
                feedback_id,
                &raw_path,
                &headers,
            )
            .await
        }
        (result, _, _) => result,
    }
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
    let (record, origin) = create_task_feedback(&state, &tenant_ctx, &task_id, &request).await?;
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
        origin: Some(origin),
        delivery: crate::feedback_channels::recorded_delivery(&record),
        reframes: recorded_reframes(&record),
    }))
}

/// Create a feedback request on `task_id` and deliver it on the task's origin
/// channel — the whole of `POST /tasks/{id}/feedback` short of the response.
///
/// The request must name the session that asks it: a request without
/// `sessionId` is refused with `400` before anything is stored
/// (`specs/REST-Service/API.md` § "Create a feedback request").
///
/// A `reframes` the caller sends is stored as sent, once the inbox item it
/// names is an item of the caller's organization (`400` otherwise;
/// `specs/Manager-Agent.md` § A sub-agent's question, FM-REQ55). Nothing
/// else about it is checked.
pub(crate) async fn create_task_feedback(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    request: &CreateFeedbackRequest,
) -> ServerResult<(
    FeedbackRequestRecord,
    ah_rest_api_contract::channels::ChannelOrigin,
)> {
    request.validate_contract().map_err(ServerError::BadRequest)?;
    raise_task_feedback(state, tenant_ctx, task_id, request).await
}

/// Create the feedback request of a human-response `wait` operation
/// (`handlers::operations`).
///
/// The same request a Manager would raise — the same body validation, the
/// same recorded origin (refused, never defaulted, when the task has none),
/// the same channel delivery — except that it may name no session. A wait is
/// started by whoever holds the task's SDK token, including callers that run
/// in no session at all (a workflow run's node, an `ah exec` script), and the
/// operation does not record the session of a caller that has one. Such a
/// request is still an inbox item, listed on its task
/// (`specs/Agent-Feedback.md` § "Create the request", approved q6).
pub(crate) async fn create_wait_feedback(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    request: &CreateFeedbackRequest,
) -> ServerResult<(
    FeedbackRequestRecord,
    ah_rest_api_contract::channels::ChannelOrigin,
)> {
    request.validate_body().map_err(ServerError::BadRequest)?;
    raise_task_feedback(state, tenant_ctx, task_id, request).await
}

/// Store and deliver a request its caller has already validated.
async fn raise_task_feedback(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    request: &CreateFeedbackRequest,
) -> ServerResult<(
    FeedbackRequestRecord,
    ah_rest_api_contract::channels::ChannelOrigin,
)> {
    if let Some(reframes) = request.reframes.as_ref() {
        let item = &reframes.inbox_item_id;
        if !crate::handlers::inbox::item_in_organization(state, tenant_ctx, item).await? {
            return Err(ServerError::BadRequest(format!(
                "`reframes` names inbox item {item}, which is not an item of this \
                 organization's inbox"
            )));
        }
    }
    let task_id = task_id.to_string();

    // The request returns on the channel its task arrived on. The origin is
    // resolved now and stored on the request, so delivery and retraction read
    // a recorded fact; a task with no recorded origin is refused rather than
    // given one (specs/Communication-Channels.md § "Channel Symmetry").
    let delivery_ctx = crate::feedback_channels::FeedbackDeliveryContext::from_state(state);
    let origin = crate::feedback_channels::resolve_feedback_origin(
        &delivery_ctx,
        tenant_ctx,
        &task_id,
        request.origin.as_ref(),
    )
    .await?;
    let origin_json = serde_json::to_value(&origin)
        .map_err(|e| ServerError::Internal(format!("Failed to serialize origin: {e}")))?;

    // Convert options from Vec<FeedbackOption> to serde_json::Value
    let options_json = serialize_optional_json(request.options.as_ref(), "options")?;
    let questions_json = serialize_optional_json(request.questions.as_ref(), "questions")?;
    let attachments_json = serialize_optional_json(request.attachments.as_ref(), "attachments")?;

    let params = CreateFeedbackRequestParams {
        task_id: task_id.clone(),
        feedback_type: contract_to_db_feedback_type(&request.feedback_type),
        // A related-options request may leave `question` out; it is listed
        // under its first question's text.
        question: request.display_question(),
        options: options_json,
        questions: questions_json,
        attachments: attachments_json,
        context: request.context.clone(),
        session_id: request.named_session().map(str::to_string),
        content_dir: request.content_dir.clone(),
        timeout: request.timeout.clone(),
        expires_at: request.expires_at.clone(),
        origin: Some(origin_json),
    };

    // The tags as the rules make them (`specs/Agent-Feedback.md` § Tags);
    // the body's validation already refused a list they refuse.
    let tags = ah_rest_api_contract::normalize_feedback_tags(&request.tags)
        .map_err(ServerError::BadRequest)?;
    let store = FeedbackRequestStore::for_database(state.db.as_ref(), tenant_ctx);
    let reframes_json = request
        .reframes
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        .map_err(|e| ServerError::Internal(format!("Failed to serialize reframes: {e}")))?;
    let record = store.create_tagged(&params, reframes_json.as_ref(), &tags).await?;
    let record = crate::feedback_channels::deliver(
        &delivery_ctx,
        tenant_ctx,
        &record,
        &origin,
        request.surface_needs(),
    )
    .await?;
    // A pending request is an `async_feedback` item: the inbox's live
    // readers re-read it now rather than at their next poll.
    state.inbox.change_signal().notify_waiters();
    Ok((record, origin))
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

    // `q` searches the requests' tags and session id with the inbox's
    // grammar (`specs/Inbox-Prioritization.md` § Searching the inbox). It is
    // applied to the rows, so with `q` the page is cut after it.
    let search = ah_rest_api_contract::InboxSearch::parse(filters.q.as_deref().unwrap_or_default());
    let filter = FeedbackRequestFilter {
        task_id: Some(task_id.clone()),
        status: status_filter,
        feedback_type: type_filter,
        session_id: filters.session_id.clone(),
        origin_channel: None,
        tag: filters.tag.clone().filter(|tag| !tag.trim().is_empty()),
        limit: if search.is_empty() {
            filters.limit
        } else {
            None
        },
        offset: if search.is_empty() {
            filters.offset
        } else {
            None
        },
        ..FeedbackRequestFilter::default()
    };

    let mut records = store.list(&filter).await?;
    if !search.is_empty() {
        records.retain(|record| {
            search.matches_subject(&ah_rest_api_contract::InboxSearchSubject {
                tags: &record.tags,
                names: record.session_id.as_deref().into_iter().collect(),
            })
        });
        let offset = usize::try_from(filters.offset.unwrap_or(0).max(0)).unwrap_or(usize::MAX);
        records = records.into_iter().skip(offset).collect();
        if let Some(limit) = filters.limit {
            records.truncate(usize::try_from(limit.max(0)).unwrap_or(usize::MAX));
        }
    }
    let total = records.len() as i64;
    let items: Vec<FeedbackResponse> = records.iter().map(record_to_response).collect();

    Ok(Json(FeedbackListResponse {
        task_id,
        items,
        total,
    }))
}

/// The feedback requests raised by any of `sessions`, oldest first, with the
/// `status` given (every status when `None`): a Manager conversation's
/// questions are its forks' (`GET /manager/conversations/{id}/feedback`,
/// FB-8). Each keeps its own task, which is where it is answered.
pub(crate) async fn feedback_of_sessions(
    state: &AppState,
    tenant_ctx: &TenantContext,
    sessions: &[String],
    status: Option<&str>,
) -> ServerResult<Vec<FeedbackResponse>> {
    let status = match status {
        None => None,
        Some(raw) => Some(
            raw.parse::<ah_local_db::FeedbackStatus>()
                .map_err(|_| ServerError::BadRequest(format!("unknown feedback status `{raw}`")))?,
        ),
    };
    let store = FeedbackRequestStore::for_database(state.db.as_ref(), tenant_ctx);
    let mut records = Vec::new();
    for session in sessions {
        let filter = FeedbackRequestFilter {
            task_id: None,
            status,
            feedback_type: None,
            session_id: Some(session.clone()),
            origin_channel: None,
            limit: None,
            offset: None,
            ..FeedbackRequestFilter::default()
        };
        records.extend(store.list(&filter).await?);
    }
    let mut seen = std::collections::HashSet::new();
    records.retain(|record| seen.insert(record.id.0));
    records.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(records.iter().map(record_to_response).collect())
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

/// Test-support seam into an answer's window between [`respond_to_feedback`]'s
/// checks (pending, not past its expiry) and the feedback store's write.
///
/// The race the endpoint must survive — the request expiring, being withdrawn
/// or being answered by someone else in between — happens between two awaits
/// of one request; a sleep cannot place it there deterministically, a probe
/// awaited at the window can. Only code can install it
/// ([`crate::config::ServerConfig::feedback_respond_probe`] is not read from
/// any configuration file), so although the `test-support` feature is on by
/// default it is `None` in every server that is not a test of this race.
#[cfg(feature = "test-support")]
#[async_trait::async_trait]
pub trait FeedbackRespondProbe: Send + Sync + std::fmt::Debug {
    /// The answer to `feedback_id` passed the handler's checks; the store has
    /// not written it.
    async fn checked(&self, feedback_id: &str);
}

/// Whether `current` already records exactly this answer — the same response,
/// comment and responder — so a retry of it is a replay, not a conflict.
fn records_identical_answer(
    current: &FeedbackRequestRecord,
    response: &serde_json::Value,
    comment: &Option<String>,
    responder_user_id: &Option<String>,
) -> bool {
    current.status == ah_local_db::FeedbackStatus::Answered
        && current.response.as_ref() == Some(response)
        && current.response_comment == *comment
        && current.responder_user_id == *responder_user_id
}

/// The answer to a feedback request, written by the store's own conditional
/// write, or — when that write is refused because the request stopped being
/// answerable after the handler checked it — the outcome the refusal stands
/// for: a request `is_replay` accepts (the identical answer already recorded)
/// is reported as the recorded row, anything else is a `409` naming the
/// request's state. A refusal is never a `500`: the store decided it
/// (`specs/Graph-Workflows.md` §"Shared operation API", human-response waits).
async fn record_answer(
    store: &FeedbackRequestStore<'_>,
    fid: FeedbackRequestId,
    response: &serde_json::Value,
    comment: &Option<String>,
    responder_user_id: &Option<String>,
    is_replay: impl Fn(&FeedbackRequestRecord) -> bool,
) -> ServerResult<FeedbackRequestRecord> {
    match store
        .respond(
            fid,
            response.clone(),
            comment.clone(),
            responder_user_id.clone(),
        )
        .await
    {
        Ok(record) => Ok(record),
        Err(ah_local_db::Error::Conflict(refusal)) => {
            let current = store
                .get(fid)
                .await?
                .ok_or_else(|| ServerError::FeedbackNotFound(fid.0.to_string()))?;
            if is_replay(&current) {
                return Ok(current);
            }
            Err(ServerError::Conflict(
                if current.is_pending() && crate::feedback_channels::is_past_expiry(&current) {
                    format!(
                        "Cannot respond to feedback request {}: it expired at {}",
                        current.id,
                        current.expires_at.as_deref().unwrap_or_default()
                    )
                } else if current.is_pending() {
                    refusal
                } else if current.status == ah_local_db::FeedbackStatus::Answered {
                    format!(
                        "Cannot respond to feedback request {}: it was answered with a \
                         different response",
                        current.id
                    )
                } else {
                    format!(
                        "Cannot respond to feedback request {}: it is {}",
                        current.id, current.status
                    )
                },
            ))
        }
        Err(error) => Err(error.into()),
    }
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
    let inbox = state.inbox.change_signal();
    let answerer = FeedbackAnswerer {
        responder_user_id: authenticated
            .user_id
            .clone()
            .or_else(|| principal.0.as_ref().map(|claims| claims.sub.clone())),
        deliverer: ah_rest_api_contract::SessionDeliverer::Human,
    };
    let answered = Box::pin(respond_and_deliver(
        tenant_ctx,
        state,
        task_id,
        feedback_id,
        request,
        answerer,
    ))
    .await;
    // An answered request leaves the inbox as its `async_feedback` item
    // (`specs/Inbox-Prioritization.md` § How the server serves it), so the
    // inbox's live readers re-read it now rather than at their next poll.
    if answered.is_ok() {
        inbox.notify_waiters();
    }
    answered
}

/// Who answers a feedback request: the responder recorded on it and who the
/// delivery to its session names.
pub(crate) struct FeedbackAnswerer {
    /// The person who answered; `None` for the Manager, which is no user.
    pub(crate) responder_user_id: Option<String>,
    /// [`ah_rest_api_contract::SessionDeliverer::Human`] for a person,
    /// [`ah_rest_api_contract::SessionDeliverer::Manager`] for the Manager.
    pub(crate) deliverer: ah_rest_api_contract::SessionDeliverer,
}

/// The Manager's answer to an async feedback request (q7, approved
/// 2026-12-10; `specs/Manager-Agent.md` § The evaluation scheduler): the same
/// path as an operator's answer, which validates, records and delivers it to
/// the session, recorded as the Manager's. The inbox is told it left.
pub(crate) async fn answer_as_manager(
    state: &AppState,
    task_id: &str,
    feedback_id: i64,
    response: serde_json::Value,
) -> ServerResult<RespondToFeedbackResponse> {
    let answered = Box::pin(respond_and_deliver(
        TenantContext::default(),
        state.clone(),
        task_id.to_string(),
        feedback_id.to_string(),
        RespondToFeedbackRequest {
            response,
            comment: None,
        },
        FeedbackAnswerer {
            responder_user_id: None,
            deliverer: ah_rest_api_contract::SessionDeliverer::Manager,
        },
    ))
    .await;
    if answered.is_ok() {
        state.inbox.change_signal().notify_waiters();
    }
    answered.map(|Json(response)| response)
}

/// The response body that carries the Manager's free-text `answer` to a
/// request of `record`'s type, or `None` when it cannot be carried faithfully
/// and the request stays the operator's: a question takes the text; an
/// options request takes the option whose id or label the answer names; a
/// confirmation takes a plain yes or no; an information request takes its
/// acknowledgement. A related-options request (`questions`) and a custom form
/// are left to the operator.
pub(crate) fn manager_response_for(
    record: &ah_local_db::FeedbackRequestRecord,
    answer: &str,
) -> Option<serde_json::Value> {
    let answer = answer.trim();
    // Any recorded related questions, parsed or not, leave the request to
    // the operator: a free-text answer cannot be split across them.
    if answer.is_empty() || record.questions.is_some() {
        return None;
    }
    match db_to_contract_feedback_type(&record.feedback_type) {
        FeedbackType::Question => Some(serde_json::json!({ "text": answer })),
        FeedbackType::Options => {
            let wanted = answer.to_lowercase();
            let options = parse_record_options(record)?;
            let chosen = options.iter().find(|option| {
                option.id.to_lowercase() == wanted || option.label.to_lowercase() == wanted
            })?;
            Some(serde_json::json!({ "selectedOptions": [chosen.id] }))
        }
        FeedbackType::Confirmation => {
            let word = answer.trim_end_matches(['.', '!']).to_lowercase();
            let confirmed = match word.as_str() {
                "yes" | "y" | "confirm" | "confirmed" | "true" => true,
                "no" | "n" | "deny" | "denied" | "false" => false,
                _ => return None,
            };
            Some(serde_json::json!({ "confirmed": confirmed }))
        }
        FeedbackType::Information => Some(serde_json::json!({ "acknowledged": true })),
        // A custom form's fields cannot be filled from one free-text answer.
        FeedbackType::CustomForm => None,
    }
}

/// [`respond_to_feedback`] short of telling the inbox, for `answerer`.
async fn respond_and_deliver(
    tenant_ctx: TenantContext,
    state: AppState,
    task_id: String,
    feedback_id: String,
    request: RespondToFeedbackRequest,
    answerer: FeedbackAnswerer,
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
    // A related-options request's answers are checked against its questions'
    // requirements, and a broken one is refused naming the requirement
    // (specs/Agent-Feedback.md § "Related options").
    let questions = parse_record_questions(&existing);
    request
        .validate_for_request(feedback_type, options.as_deref(), questions.as_deref())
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
    let FeedbackAnswerer {
        responder_user_id,
        deliverer,
    } = answerer;

    // A lost success response is safe to retry, but only with the exact
    // source decision that was atomically finalized. A different answer,
    // comment, or authenticated responder is a real conflict.
    // A request past its `expiresAt` is expired whether or not anything has
    // recorded that yet (specs/REST-Service/API.md: "After expiry the server
    // moves the request to `expired`"), and responding to an expired request
    // is a conflict. The store refuses the write on the same predicate, so an
    // answer racing the expiry cannot slip in after this check either.
    if existing.is_pending() && crate::feedback_channels::is_past_expiry(&existing) {
        return Err(ServerError::Conflict(format!(
            "Cannot respond to feedback request {}: it expired at {}",
            existing.id,
            existing.expires_at.as_deref().unwrap_or_default()
        )));
    }
    if !existing.is_pending() {
        if records_identical_answer(&existing, &response_payload, &comment, &responder_user_id) {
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

    // Everything above is a CHECK; the request can still expire, be withdrawn
    // or be answered before the write below. The store's conditional write
    // decides that race (`record_answer`).
    #[cfg(feature = "test-support")]
    if let Some(probe) = state.config.feedback_respond_probe.as_ref() {
        probe.checked(&feedback_id).await;
    }

    // A relayed request mirrors one raised on the server the task was handed
    // off to, where the agent waits. The answer goes there first; it is
    // recorded here only once that server accepted it, so this server never
    // reports an answer the agent will not receive (`crate::feedback_relay`).
    if let Some(relayed) = crate::feedback_relay::RelayedFeedback::of_record(&existing) {
        let controller = state.task_controller.as_ref().ok_or_else(|| {
            ServerError::ServiceUnavailable(
                "answering a relayed feedback request needs the task executor that made the \
                 hand-off"
                    .to_string(),
            )
        })?;
        controller
            .respond_to_relayed_feedback(&relayed, &request)
            .await
            .map_err(crate::feedback_relay::RemoteFeedbackError::into_server_error)?;
        // The relay may have settled the mirror between the forward and this
        // write. The server running the task accepted THIS answer, so an
        // answered mirror (which the relay records without a responder) is
        // this answer, not a conflict.
        let record = record_answer(
            &store,
            fid,
            &response_payload,
            &comment,
            &responder_user_id,
            |current| current.status == ah_local_db::FeedbackStatus::Answered,
        )
        .await?;
        return Ok(Json(RespondToFeedbackResponse {
            id: record.id.0.to_string(),
            task_id: record.task_id,
            status: db_to_contract_status(&record.status),
            delivery_operation_id: None,
            delivery_operation_state: None,
            message: Some(
                "Feedback response delivered to the server running the task and recorded"
                    .to_string(),
            ),
            response: response_payload,
            comment,
        }));
    }

    let Some(session_id) = existing.session_id.as_deref() else {
        let record = record_answer(
            &store,
            fid,
            &response_payload,
            &comment,
            &responder_user_id,
            |current| {
                records_identical_answer(current, &response_payload, &comment, &responder_user_id)
            },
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
    // Boxed for the same reason as the guarded respond route's `send`
    // (`crate::manager_consent::guarded::respond_to_feedback`): session
    // delivery's future is large in an unoptimized build.
    let delivery = Box::pin(crate::session_delivery::deliver_feedback_response(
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
            deliverer,
        },
    ))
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

    let record = withdraw_task_feedback(&state, &tenant_ctx, existing).await?;

    // A withdrawn request leaves the inbox as its `async_feedback` item.
    state.inbox.change_signal().notify_waiters();
    Ok(Json(WithdrawFeedbackResponse {
        id: record.id.0.to_string(),
        task_id: record.task_id,
        status: db_to_contract_status(&record.status),
        message: Some("Feedback request withdrawn successfully".to_string()),
    }))
}

/// Withdraw a pending feedback request and take its announcement off
/// whichever channel carried it (a stale announcement sends the user to a
/// request that no longer exists), recorded with the withdrawal.
///
/// Shared with the human-response `wait` operation, which withdraws the
/// request it raised when the wait is cancelled or times out.
pub(crate) async fn withdraw_task_feedback(
    state: &AppState,
    tenant_ctx: &TenantContext,
    existing: FeedbackRequestRecord,
) -> ServerResult<FeedbackRequestRecord> {
    crate::feedback_channels::withdraw(
        &crate::feedback_channels::FeedbackDeliveryContext::from_state(state),
        tenant_ctx,
        existing,
    )
    .await
}

/// Record the speculative exploration of a request's candidate answers.
///
/// PUT /api/v1/tasks/{id}/feedback/{fid}/exploration
///
/// The body is the whole [`FeedbackExploration`], which replaces the stored
/// one. Every write is checked before anything is stored
/// (`specs/Agent-Feedback.md` § "Speculative exploration"):
///
/// - against the request (`400`): only an `options` request is explorable,
///   every explored answer is one of its options, and the record agrees with
///   the request's lifecycle — nothing is `kept` while pending, an answered
///   request keeps exactly the directions its response chose and prunes the
///   rest, a withdrawn or expired one prunes everything;
/// - against the stored record (`409`): answers are only ever added, pruning
///   is final, and an answer keeps the session it was given; a concurrent
///   update that changed the stored record in between is also `409`;
/// - against the task (`400`): every session the record newly names belongs
///   to this request's task in this tenant. A session already recorded is not
///   re-checked once it is pruned, because cancelling it deleted its row —
///   which is why the record exists.
pub async fn put_feedback_exploration(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
    Json(exploration): Json<FeedbackExploration>,
) -> ServerResult<Json<FeedbackResponse>> {
    let fid = parse_feedback_id(&feedback_id)?;
    let store = FeedbackRequestStore::for_database(state.db.as_ref(), &tenant_ctx);
    let existing = store
        .get(fid)
        .await?
        .ok_or_else(|| ServerError::FeedbackNotFound(feedback_id.clone()))?;
    if existing.task_id != task_id {
        return Err(ServerError::FeedbackNotFound(feedback_id));
    }

    let options = parse_record_options(&existing);
    exploration
        .validate_for_request(
            db_to_contract_feedback_type(&existing.feedback_type),
            options.as_deref(),
            db_to_contract_status(&existing.status),
            existing.response.as_ref(),
        )
        .map_err(ServerError::BadRequest)?;

    let previous = match existing.exploration.as_ref() {
        Some(value) => Some(serde_json::from_value::<FeedbackExploration>(value.clone()).map_err(
            |error| {
                ServerError::Internal(format!(
                    "the stored exploration of feedback request {feedback_id} is unreadable: {error}"
                ))
            },
        )?),
        None => None,
    };
    if let Some(previous) = previous.as_ref() {
        exploration.validate_successor_of(previous).map_err(ServerError::Conflict)?;
    }

    let to_verify = exploration.sessions_to_verify(previous.as_ref());
    if !to_verify.is_empty() {
        let task_sessions = task_session_ids(&state, &tenant_ctx, &task_id).await?;
        if let Some(stranger) = to_verify.iter().find(|session| !task_sessions.contains(**session))
        {
            return Err(ServerError::BadRequest(format!(
                "session '{stranger}' is not a session of task {task_id}; an exploration may only \
                 name the task's own sessions"
            )));
        }
    }

    let value = serde_json::to_value(&exploration)
        .map_err(|e| ServerError::Internal(format!("Failed to serialize exploration: {e}")))?;
    let record = store
        .set_exploration(fid, existing.exploration.as_ref(), &value)
        .await?
        .ok_or_else(|| {
            ServerError::Conflict(format!(
                "the exploration of feedback request {feedback_id} changed while this update was \
                 being made; re-read it and apply the decision again"
            ))
        })?;
    Ok(Json(record_to_response(&record)))
}

/// Change a feedback request's tags.
///
/// PATCH /api/v1/tasks/{id}/feedback/{fid}/tags (`specs/Agent-Feedback.md`
/// § Tags, AFB-REQ8): at any time, whatever the request's status.
pub async fn patch_feedback_tags(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
    body: Bytes,
) -> ServerResult<Json<ah_rest_api_contract::FeedbackTagsResponse>> {
    let change = parse_tags_change(&body)?;
    let fid = parse_feedback_id(&feedback_id)?;
    change_feedback_tags(&state, &tenant_ctx, fid, &feedback_id, &change, |record| {
        record.task_id == task_id
    })
    .await
}

/// Change the tags of a feedback request a session raised.
///
/// PATCH /api/v1/sessions/{id}/feedback/{request}/tags: the request is found
/// by its id among the requests `{id}` raised, so a client holding an inbox
/// item's `session.id` and `requestId` needs no task id. A request id that
/// names no feedback request of that session (another session's, or a
/// question the recorder parked, which has no tags) is `404`.
///
/// On a daemon, a session it does not hold but its fleet index lists (an item
/// of a connected server in its merged inbox) has its change forwarded to
/// that server, as the answer route forwards an answer
/// (`specs/Inbox-Prioritization.md` § "A fleet's inbox through the local
/// daemon", "Acting on an item"); the server's answer, or refusal, is
/// relayed, its tags cleaned as every remote tag is
/// ([`ah_rest_api_contract::sanitize_remote_tags`]).
pub async fn patch_session_feedback_tags(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, request_id)): Path<(String, String)>,
    body: Bytes,
) -> ServerResult<Json<ah_rest_api_contract::FeedbackTagsResponse>> {
    let change = parse_tags_change(&body)?;
    let local = match request_id.trim().parse::<i64>() {
        Ok(fid) => {
            change_feedback_tags(
                &state,
                &tenant_ctx,
                FeedbackRequestId(fid),
                &request_id,
                &change,
                |record| record.session_id.as_deref() == Some(session_id.as_str()),
            )
            .await
        }
        Err(_) => Err(ServerError::FeedbackNotFound(request_id.clone())),
    };
    match local {
        Err(ServerError::FeedbackNotFound(missing)) => {
            match forward_fleet_tags(&state, &tenant_ctx, &session_id, &request_id, &change).await?
            {
                Some(answer) => Ok(Json(answer)),
                None => Err(ServerError::FeedbackNotFound(missing)),
            }
        }
        other => other,
    }
}

/// The change forwarded to the server holding `session_id`, when this server
/// is a daemon whose fleet index lists that session and holds no session of
/// that id itself; `None` otherwise (the request is simply not found).
async fn forward_fleet_tags(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    request_id: &str,
    change: &ah_rest_api_contract::FeedbackTagsChange,
) -> ServerResult<Option<ah_rest_api_contract::FeedbackTagsResponse>> {
    let Some(upstream) = crate::handlers::fleet_sessions::upstream(state) else {
        return Ok(None);
    };
    let Some(entry) =
        crate::handlers::fleet_sessions::find_fleet_session(upstream.as_ref(), session_id)
    else {
        return Ok(None);
    };
    // A session of this server is answered here, never forwarded.
    match crate::handlers::sessions::require_tenant_session_row(state, tenant_ctx, session_id).await
    {
        Ok(()) => return Ok(None),
        Err(ServerError::SessionNotFound(_)) => {}
        Err(error) => return Err(error),
    }
    let mut answer = upstream
        .set_question_tags(&entry.server, &entry.session_id, request_id, change)
        .await?;
    answer.tags = ah_rest_api_contract::sanitize_remote_tags(&answer.tags);
    Ok(Some(answer))
}

/// The tags change a body asks for: `400` naming the problem for a body that
/// is not one (unknown fields, wrong types, `set` with `clear`, nothing to
/// do), rather than the framework's `422`.
fn parse_tags_change(body: &[u8]) -> ServerResult<ah_rest_api_contract::FeedbackTagsChange> {
    let change: ah_rest_api_contract::FeedbackTagsChange = serde_json::from_slice(body)
        .map_err(|error| ServerError::BadRequest(format!("not a tags change: {error}")))?;
    change.validate().map_err(ServerError::BadRequest)?;
    Ok(change)
}

/// Apply `change` to request `fid` when `owns` accepts it (else `404`, as for
/// a request of another task or session): the store reads and writes the
/// tags in one transaction, so concurrent changes are all kept. A change that
/// altered the tags wakes the inbox's live readers (the stream sends `rank`)
/// and is logged on the request's session as `feedback_tags_changed`. A
/// change that leaves the tags as they are is a true no-op: it answers the
/// stored record without opening a write, waking a reader or logging.
async fn change_feedback_tags(
    state: &AppState,
    tenant_ctx: &TenantContext,
    fid: FeedbackRequestId,
    shown_id: &str,
    change: &ah_rest_api_contract::FeedbackTagsChange,
    owns: impl Fn(&FeedbackRequestRecord) -> bool,
) -> ServerResult<Json<ah_rest_api_contract::FeedbackTagsResponse>> {
    let store = FeedbackRequestStore::for_database(state.db.as_ref(), tenant_ctx);
    let existing = store
        .get(fid)
        .await?
        .filter(|record| owns(record))
        .ok_or_else(|| ServerError::FeedbackNotFound(shown_id.to_string()))?;
    if crate::feedback_relay::RelayedFeedback::of_record(&existing).is_some() {
        return Err(ServerError::Conflict(
            "a relayed feedback request's tags follow the request on the server running the \
             task; change them there"
                .to_string(),
        ));
    }
    // A change that leaves the stored tags as they are writes nothing (no
    // `UPDATE`, not even the store's row lock), wakes no reader and logs
    // nothing; a refusal is the same `400` the store's pass would give.
    let unchanged = change.apply(&existing.tags).map_err(ServerError::BadRequest)?;
    if unchanged == existing.tags {
        return Ok(Json(ah_rest_api_contract::FeedbackTagsResponse {
            id: existing.id.0.to_string(),
            task_id: existing.task_id.clone(),
            session_id: existing.session_id.clone(),
            tags: existing.tags,
        }));
    }
    let (record, changed) =
        match store.update_tags(existing.id, |current| change.apply(current)).await? {
            ah_local_db::FeedbackTagsUpdate::NotFound => {
                return Err(ServerError::FeedbackNotFound(shown_id.to_string()));
            }
            ah_local_db::FeedbackTagsUpdate::Refused(reason) => {
                return Err(ServerError::BadRequest(reason));
            }
            ah_local_db::FeedbackTagsUpdate::Updated { record, changed } => (*record, changed),
        };
    if changed {
        // An item's content changed: the inbox stream's readers re-read it
        // (`crate::handlers::inbox_events`, reason `rank`).
        state.inbox.change_signal().notify_waiters();
        if let Some(session_id) = record.session_id.as_deref() {
            let payload = serde_json::json!({
                "event": "feedback_tags_changed",
                "taskId": record.task_id,
                "feedbackId": record.id.0.to_string(),
                "tags": record.tags,
            });
            let event = SessionEvent::log(
                SessionLogLevel::Info,
                payload.to_string(),
                None,
                Utc::now().timestamp_millis() as u64,
            );
            // The log line is a record of the change, not the change: a
            // session store that cannot take it leaves the tags changed.
            if let Err(error) = state.session_store.add_session_event(session_id, event).await {
                tracing::warn!(
                    %error,
                    session_id,
                    feedback_id = %record.id,
                    "could not log a feedback request's tags change on its session"
                );
            }
        }
    }
    Ok(Json(ah_rest_api_contract::FeedbackTagsResponse {
        id: record.id.0.to_string(),
        task_id: record.task_id.clone(),
        session_id: record.session_id.clone(),
        tags: record.tags,
    }))
}

/// The ids of every session of `task_id` the tenant can see.
async fn task_session_ids(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<std::collections::HashSet<String>> {
    let sessions = state
        .session_store
        .list_sessions_for_tenant(
            &ah_rest_api_contract::FilterQuery {
                task_id: Some(task_id.to_string()),
                // The whole list: membership must not depend on which page a
                // session happens to sort onto.
                per_page: Some(0),
                ..ah_rest_api_contract::FilterQuery::default()
            },
            tenant_ctx.org_id().as_ref(),
            false,
        )
        .await
        .map_err(|err| {
            ServerError::Internal(format!("failed to list the task's sessions: {err}"))
        })?;
    Ok(sessions.into_iter().map(|session| session.id).collect())
}

/// Default and maximum page sizes of a surface feed.
const FEEDBACK_FEED_DEFAULT_LIMIT: i64 = 100;
const FEEDBACK_FEED_MAX_LIMIT: i64 = 500;

/// The feedback feed of one channel: what that surface has to show.
///
/// GET /api/v1/feedback-deliveries?channel=tray
///
/// Agent Harbor's own surfaces (launcher, tray, WebUI, CLI) read their
/// deliveries here. Items are the deliveries live on the channel — delivered
/// or failed, on a pending request — plus retracted ones, so a surface that
/// shows an announcement also learns that it was withdrawn and removes it.
/// Deliveries of answered or expired requests are omitted.
pub async fn list_feedback_deliveries(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<FeedbackDeliveryFeedQuery>,
) -> ServerResult<Json<FeedbackDeliveryFeed>> {
    let channel = query
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|channel| !channel.is_empty())
        .ok_or_else(|| ServerError::BadRequest("the 'channel' query parameter is required".into()))?
        .to_string();
    ah_rest_api_contract::ChannelOrigin::surface(&channel)
        .validate()
        .map_err(ServerError::BadRequest)?;
    let limit = query.limit.unwrap_or(FEEDBACK_FEED_DEFAULT_LIMIT);
    if !(1..=FEEDBACK_FEED_MAX_LIMIT).contains(&limit) {
        return Err(ServerError::BadRequest(format!(
            "limit must be between 1 and {FEEDBACK_FEED_MAX_LIMIT}"
        )));
    }

    let store = FeedbackRequestStore::for_database(state.db.as_ref(), &tenant_ctx);
    let records = store
        .list(&FeedbackRequestFilter {
            origin_channel: Some(channel.clone()),
            limit: Some(limit),
            ..FeedbackRequestFilter::default()
        })
        .await?;
    let items = records
        .iter()
        .filter_map(|record| {
            let delivery = crate::feedback_channels::recorded_delivery(record)?;
            let live = record.is_pending() && delivery.state != FeedbackDeliveryState::Retracted;
            let retracted = delivery.state == FeedbackDeliveryState::Retracted;
            (live || retracted).then(|| FeedbackDeliveryFeedItem {
                feedback_id: record.id.0.to_string(),
                task_id: record.task_id.clone(),
                feedback_type: db_to_contract_feedback_type(&record.feedback_type),
                question: record.question.clone(),
                status: db_to_contract_status(&record.status),
                delivery,
                derived: crate::feedback_channels::recorded_derived_mockup(record),
            })
        })
        .collect();
    Ok(Json(FeedbackDeliveryFeed { channel, items }))
}

/// List files in a feedback content directory.
///
/// GET /api/v1/tasks/{id}/feedback/{fid}/content
pub async fn list_feedback_content(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
) -> ServerResult<Response> {
    let (_record, location) =
        feedback_content_root(&state, &tenant_ctx, &task_id, &feedback_id).await?;
    let list = content_list_response_blocking(task_id, feedback_id, location.root).await?;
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
    let (_record, location) =
        feedback_content_root(&state, &tenant_ctx, &task_id, &feedback_id).await?;
    let accept = headers.get(ACCEPT).and_then(|value| value.to_str().ok()).unwrap_or_default();
    if accept.contains("application/json") {
        let list = content_list_response_blocking(task_id, feedback_id, location.root).await?;
        let response = Json(list).into_response();
        return Ok(response_with_feedback_content_headers(
            response,
            FEEDBACK_CONTENT_CACHE_CONTROL,
        ));
    }

    serve_feedback_content_from(
        &state,
        &tenant_ctx,
        &task_id,
        &feedback_id,
        location,
        "index.html".to_string(),
        headers,
    )
    .await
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
    let (_record, location) =
        feedback_content_root(&state, &tenant_ctx, &task_id, &feedback_id).await?;
    serve_feedback_content_from(
        &state,
        &tenant_ctx,
        &task_id,
        &feedback_id,
        location,
        path,
        headers,
    )
    .await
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
    let (_record, location) =
        feedback_content_root(&state, &tenant_ctx, &task_id, &feedback_id).await?;
    let root = location.root;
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
    let (_record, location) =
        feedback_content_root(&state, &tenant_ctx, &task_id, &feedback_id).await?;
    let (_relative_path, absolute_path) = content_file_path(&location.root, &path)?;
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

/// The feedback kit's stylesheet.
///
/// GET /api/v1/feedback-kit.css
pub async fn serve_feedback_kit_css() -> Response<Body> {
    let response = (
        StatusCode::OK,
        Body::from(FEEDBACK_KIT_CSS.as_bytes().to_vec()),
    )
        .into_response();
    response_with_feedback_kit_headers(response, "text/css; charset=utf-8")
}

/// The feedback kit's reference, the instructions a form-authoring agent is given.
///
/// GET /api/v1/feedback-kit.md
pub async fn serve_feedback_kit_md() -> Response<Body> {
    let response = (
        StatusCode::OK,
        Body::from(FEEDBACK_KIT_MD.as_bytes().to_vec()),
    )
        .into_response();
    response_with_feedback_kit_headers(response, "text/markdown; charset=utf-8")
}

#[cfg(test)]
mod manager_response_tests {
    //! The body that carries the Manager's free-text answer to each request
    //! type (q7). Pure: no store, no server.
    use super::*;

    fn record(
        feedback_type: ah_local_db::FeedbackType,
        options: Option<serde_json::Value>,
        questions: Option<serde_json::Value>,
    ) -> FeedbackRequestRecord {
        FeedbackRequestRecord {
            id: FeedbackRequestId(1),
            task_id: "task".into(),
            feedback_type,
            question: "Which?".into(),
            options,
            attachments: None,
            context: None,
            session_id: Some("s".into()),
            content_dir: None,
            timeout: None,
            status: ah_local_db::FeedbackStatus::Pending,
            delivery_operation_id: None,
            delivery_operation_state: None,
            response: None,
            response_comment: None,
            created_at: "2026-12-12T00:00:00Z".into(),
            updated_at: "2026-12-12T00:00:00Z".into(),
            expires_at: None,
            responder_user_id: None,
            answered_at: None,
            origin: None,
            channel_delivery: None,
            relayed_from: None,
            exploration: None,
            questions,
            reframes: None,
            tags: Vec::new(),
        }
    }

    /// Each type takes the body its validation asks for, and an answer that
    /// names no option, a yes-or-no question answered otherwise, and a
    /// related-options request are left to the operator (`None`).
    ///
    /// Fails if an answer is forced into a type that cannot carry it, which
    /// would answer the agent with something the Manager did not say.
    #[test]
    fn the_managers_answer_is_carried_only_where_it_fits() {
        use ah_local_db::FeedbackType as T;
        let options = Some(serde_json::json!([
            { "id": "v1", "label": "Schema v1" },
            { "id": "v2", "label": "Schema v2" },
        ]));
        assert_eq!(
            manager_response_for(&record(T::Question, None, None), " Use v2. "),
            Some(serde_json::json!({ "text": "Use v2." }))
        );
        assert_eq!(
            manager_response_for(&record(T::Options, options.clone(), None), "schema v2"),
            Some(serde_json::json!({ "selectedOptions": ["v2"] }))
        );
        assert_eq!(
            manager_response_for(&record(T::Options, options.clone(), None), "V1"),
            Some(serde_json::json!({ "selectedOptions": ["v1"] }))
        );
        assert_eq!(
            manager_response_for(&record(T::Options, options, None), "something else"),
            None
        );
        assert_eq!(
            manager_response_for(&record(T::Confirmation, None, None), "Yes."),
            Some(serde_json::json!({ "confirmed": true }))
        );
        assert_eq!(
            manager_response_for(&record(T::Confirmation, None, None), "maybe"),
            None
        );
        assert_eq!(
            manager_response_for(&record(T::Information, None, None), "noted"),
            Some(serde_json::json!({ "acknowledged": true }))
        );
        assert_eq!(
            manager_response_for(&record(T::Question, None, None), "   "),
            None
        );
        assert_eq!(
            manager_response_for(&record(T::CustomForm, None, None), "anything"),
            None
        );
        let related = Some(serde_json::json!([{ "id": "q1", "question": "A?", "options": [] }]));
        assert_eq!(
            manager_response_for(&record(T::Options, None, related), "anything"),
            None
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::{CreateTaskParams, TaskId, TaskStore};
    use ah_rest_api_contract::{ChannelOrigin, FeedbackDeliveryMode, builtin_channel};

    /// The helper and the kit are served from the one copy in
    /// assets/feedback-kit/, each with its content type.
    #[tokio::test]
    async fn serves_the_feedback_kit_files_with_their_content_types() {
        for (response, content_type, asset) in [
            (
                serve_feedback_client_js().await,
                "application/javascript; charset=utf-8",
                FEEDBACK_CLIENT_JS,
            ),
            (
                serve_feedback_kit_css().await,
                "text/css; charset=utf-8",
                FEEDBACK_KIT_CSS,
            ),
            (
                serve_feedback_kit_md().await,
                "text/markdown; charset=utf-8",
                FEEDBACK_KIT_MD,
            ),
        ] {
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[CONTENT_TYPE], content_type);
            assert_eq!(response.headers()["x-content-type-options"], "nosniff");
            assert_eq!(response.headers()[CACHE_CONTROL], "public, no-cache");
            let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
            assert_eq!(body, asset.as_bytes());
        }
        assert!(FEEDBACK_CLIENT_JS.contains("ah.feedback.v1"));
        assert!(FEEDBACK_CLIENT_JS.contains("data-ah-submit"));
        assert!(FEEDBACK_KIT_CSS.contains(".ah-compare"));
        assert!(FEEDBACK_KIT_MD.contains("AhFeedback.chart"));
    }

    /// A server state over an in-memory database with two tasks: one that
    /// recorded the launcher as its origin when it was created, and one
    /// created before origins were recorded.
    async fn origin_fixture() -> (AppState, TenantContext) {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let state = deps.into_state();
        let tenant = TenantContext::default();
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES (?, 'Origin org', 'origin-org', \
             'active') ON CONFLICT(id) DO NOTHING",
        )
        .bind(tenant.org_id().as_str())
        .execute(state.db.pool())
        .await
        .expect("seed org");
        let tasks = TaskStore::for_database(state.db.as_ref(), &tenant);
        for task_id in ["task-from-launcher", "task-without-origin"] {
            tasks
                .create(&CreateTaskParams {
                    id: Some(TaskId(task_id.to_string())),
                    prompt: "origin fixture".to_string(),
                    workspace_path: None,
                    created_by_user_id: None,
                })
                .await
                .expect("create task");
        }
        crate::feedback_channels::record_task_origin(
            &state,
            &tenant,
            "task-from-launcher",
            &ChannelOrigin::surface(builtin_channel::LAUNCHER),
        )
        .await
        .expect("record the launcher origin");
        (state, tenant)
    }

    fn question(origin: Option<ChannelOrigin>) -> CreateFeedbackRequest {
        let mut request: CreateFeedbackRequest = serde_json::from_value(serde_json::json!({
            "type": "question",
            "question": "Which layout did you mean?",
            "sessionId": "session-from-launcher",
        }))
        .expect("question request parses");
        request.origin = origin;
        request
    }

    async fn create(
        state: &AppState,
        tenant: &TenantContext,
        task_id: &str,
        request: CreateFeedbackRequest,
    ) -> ServerResult<CreateFeedbackResponse> {
        create_feedback_for_task(
            Extension(tenant.clone()),
            State(state.clone()),
            Path(task_id.to_string()),
            Json(request),
        )
        .await
        .map(|Json(response)| response)
    }

    async fn feed(state: &AppState, tenant: &TenantContext, channel: &str) -> Vec<String> {
        let Json(feed) = list_feedback_deliveries(
            Extension(tenant.clone()),
            State(state.clone()),
            Query(FeedbackDeliveryFeedQuery {
                channel: Some(channel.to_string()),
                limit: None,
            }),
        )
        .await
        .expect("feed");
        feed.items.into_iter().map(|item| item.feedback_id).collect()
    }

    /// Creating a feedback request stores the channel the task arrived on, and
    /// a request created with no origin is refused rather than defaulted.
    ///
    /// The accepted request carries its task's recorded origin on the stored
    /// row and is delivered on that channel's feed. The task's origin is then
    /// changed underneath it, and the request still reports — and is still
    /// delivered on — the origin it recorded at creation. The refused case is
    /// the same call on a task with no recorded origin: `400`, and no row is
    /// written. Fails if the origin is reconstructed at delivery time, where
    /// the information has already been lost.
    ///
    /// @tag ah-rest-server
    /// @spec specs/Communication-Channels.md
    /// @spec specs/Agent-Feedback.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_the_originating_channel_is_recorded_on_the_request_rather_than_inferred() {
        let (state, tenant) = origin_fixture().await;
        let launcher = ChannelOrigin::surface(builtin_channel::LAUNCHER);

        let created = create(&state, &tenant, "task-from-launcher", question(None))
            .await
            .expect("a task with a recorded origin accepts feedback requests");
        assert_eq!(created.origin.as_ref(), Some(&launcher));
        let delivery = created.delivery.as_ref().expect("the request was delivered");
        assert_eq!(delivery.channel, builtin_channel::LAUNCHER);
        assert_eq!(delivery.mode, FeedbackDeliveryMode::Request);

        // Recorded on the request row itself.
        let fid = parse_feedback_id(&created.id).expect("numeric feedback id");
        let store = FeedbackRequestStore::for_database(state.db.as_ref(), &tenant);
        let row = store.get(fid).await.expect("read").expect("row exists");
        assert_eq!(row.origin_channel(), Some(builtin_channel::LAUNCHER));

        // The task's origin changes after the request was raised. A request
        // that looked its origin up at delivery time would follow the change;
        // the recorded one does not.
        crate::feedback_channels::record_task_origin(
            &state,
            &tenant,
            "task-from-launcher",
            &ChannelOrigin::surface(builtin_channel::WEBUI),
        )
        .await
        .expect("change the task origin");
        let Json(read_back) = get_feedback(
            Extension(tenant.clone()),
            State(state.clone()),
            Path(("task-from-launcher".to_string(), created.id.clone())),
        )
        .await
        .expect("get feedback");
        assert_eq!(read_back.origin.as_ref(), Some(&launcher));
        assert_eq!(
            feed(&state, &tenant, builtin_channel::LAUNCHER).await,
            vec![created.id.clone()]
        );
        assert!(feed(&state, &tenant, builtin_channel::WEBUI).await.is_empty());

        // Same call, a task with no recorded origin: refused, nothing written.
        let refused = create(&state, &tenant, "task-without-origin", question(None)).await;
        assert!(
            matches!(&refused, Err(ServerError::BadRequest(message)) if message.contains("no recorded origin")),
            "a request with no origin must be refused, got {refused:?}"
        );
        assert!(store.list_by_task("task-without-origin").await.expect("list").is_empty());

        // The refusal is about the missing origin and nothing else: naming one
        // explicitly is accepted and recorded as given.
        let tray = ChannelOrigin::surface(builtin_channel::TRAY);
        let explicit = create(
            &state,
            &tenant,
            "task-without-origin",
            question(Some(tray.clone())),
        )
        .await
        .expect("an explicit origin is accepted");
        assert_eq!(explicit.origin, Some(tray));
    }

    /// A request for a task the tenant does not have is `404`, with or
    /// without an explicit origin, and writes nothing: the missing thing is
    /// the task, not its channel.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_request_for_an_unknown_task_is_not_found_rather_than_originless() {
        let (state, tenant) = origin_fixture().await;
        for origin in [None, Some(ChannelOrigin::surface(builtin_channel::TRAY))] {
            let result = create(&state, &tenant, "no-such-task", question(origin.clone())).await;
            assert!(
                matches!(&result, Err(ServerError::TaskNotFound(id)) if id == "no-such-task"),
                "origin={origin:?}: expected TaskNotFound, got {result:?}"
            );
        }
        let store = FeedbackRequestStore::for_database(state.db.as_ref(), &tenant);
        assert!(store.list_by_task("no-such-task").await.expect("list").is_empty());
    }

    /// POST `body` to the feedback-creation route of a router that holds only
    /// [`create_feedback_for_task`], exactly as the server mounts it, and
    /// return the status and body. Going through the router rather than
    /// calling the function keeps the handler's own request extraction in the
    /// path, which is where a malformed body is refused.
    async fn post_feedback(
        state: &AppState,
        tenant: &TenantContext,
        task_id: &str,
        body: serde_json::Value,
    ) -> (axum::http::StatusCode, String) {
        use tower::ServiceExt as _;
        let router = axum::Router::new()
            .route(
                "/api/v1/tasks/:id/feedback",
                axum::routing::post(create_feedback_for_task),
            )
            .layer(Extension(tenant.clone()))
            .with_state(state.clone());
        let response = router
            .oneshot(
                axum::http::Request::post(format!("/api/v1/tasks/{task_id}/feedback"))
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from(body.to_string()))
                    .expect("request"),
            )
            .await
            .expect("router answers");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.expect("body");
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The handler rejects a feedback request whose attachment is marked
    /// derived and carries no disclaimer, using the accepted case's
    /// scaffolding plus that one field.
    ///
    /// The accepted request offers a mockup marked derived with its
    /// disclaimer; it is created, stored, and read back and listed on the
    /// tray's feed with the disclaimer. Each refused request is that same
    /// body with one change to the marker -- the disclaimer removed, the
    /// marker reduced to `true`, the disclaimer reworded so it drops a half,
    /// or the disclaimer set beside the marker instead of in it -- and each
    /// is refused at creation with the refusal naming the disclaimer, and
    /// leaves no request behind. The forgetful case is covered too: a mockup
    /// that names its source capture but no marker is accepted and stored
    /// derived, disclaimer included. Fails if the check is advisory at
    /// creation, which leaves every renderer to be the last line of defence.
    ///
    /// @tag agent-question
    /// @tag ah-rest-server
    /// @spec specs/Design-First-Product-Development.md
    /// @spec specs/Agent-Feedback.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_creating_a_derived_request_without_the_disclaimer_is_refused() {
        use ah_rest_api_contract::DERIVED_MOCKUP_DISCLAIMER;
        use axum::http::StatusCode;

        let log_path = std::env::temp_dir().join(format!(
            "ah-feedback-derived-refused-{}.log",
            std::process::id()
        ));
        let mut log = String::new();
        let (state, tenant) = origin_fixture().await;
        const TASK: &str = "task-from-launcher";

        let body = |mockup: serde_json::Value| {
            serde_json::json!({
                "type": "question",
                "question": "Is this the change you want on the settings screen?",
                "sessionId": "session-from-launcher",
                "attachments": [mockup]
            })
        };
        let mockup = |patch: serde_json::Value| {
            let mut value = serde_json::json!({
                "id": "mockup-settings",
                "type": "image",
                "src": "assets/mockup-settings.png",
                "width": 968,
                "height": 644,
                "derived": { "disclaimer": DERIVED_MOCKUP_DISCLAIMER }
            });
            for (key, field) in patch.as_object().expect("patch") {
                if field.is_null() {
                    value.as_object_mut().expect("object").remove(key);
                } else {
                    value[key] = field.clone();
                }
            }
            value
        };
        let store = FeedbackRequestStore::for_database(state.db.as_ref(), &tenant);

        // The accepted case.
        let (status, text) =
            post_feedback(&state, &tenant, TASK, body(mockup(serde_json::json!({})))).await;
        log.push_str(&format!("accepted: {status} {text}\n"));
        std::fs::write(&log_path, &log).expect("write log");
        assert_eq!(status, StatusCode::OK, "log: {}", log_path.display());
        let created: CreateFeedbackResponse = serde_json::from_str(&text).expect("created");
        let Json(read_back) = get_feedback(
            Extension(tenant.clone()),
            State(state.clone()),
            Path((TASK.to_string(), created.id.clone())),
        )
        .await
        .expect("read back");
        let stored = read_back.attachments.as_deref().expect("attachments");
        assert_eq!(
            stored[0].derived.map(|derived| derived.disclaimer()),
            Some(DERIVED_MOCKUP_DISCLAIMER),
            "log: {}",
            log_path.display()
        );
        let Json(launcher_feed) = list_feedback_deliveries(
            Extension(tenant.clone()),
            State(state.clone()),
            Query(FeedbackDeliveryFeedQuery {
                channel: Some(builtin_channel::LAUNCHER.to_string()),
                limit: None,
            }),
        )
        .await
        .expect("feed");
        assert_eq!(
            launcher_feed.items[0].derived.map(|derived| derived.disclaimer()),
            Some(DERIVED_MOCKUP_DISCLAIMER),
            "the feed lists the request with its disclaimer; log: {}",
            log_path.display()
        );
        let before = store.list_by_task(TASK).await.expect("list").len();

        // The same scaffolding, one field changed: refused, nothing written.
        let reworded = "This is a visual mockup, not a rendering of your actual product.";
        for (label, patch) in [
            ("disclaimer removed", serde_json::json!({ "derived": {} })),
            (
                "marker as a boolean",
                serde_json::json!({ "derived": true }),
            ),
            (
                "disclaimer reworded",
                serde_json::json!({ "derived": { "disclaimer": reworded } }),
            ),
            (
                "disclaimer without the marker",
                serde_json::json!({ "derived": null, "disclaimer": DERIVED_MOCKUP_DISCLAIMER }),
            ),
        ] {
            let (status, text) = post_feedback(&state, &tenant, TASK, body(mockup(patch))).await;
            log.push_str(&format!("{label}: {status} {text}\n"));
            std::fs::write(&log_path, &log).expect("write log");
            assert!(
                status.is_client_error(),
                "{label}: a derived mockup without its disclaimer must be refused, got {status}; log: {}",
                log_path.display()
            );
            assert!(
                text.contains("disclaimer"),
                "{label}: the refusal names the disclaimer; log: {}",
                log_path.display()
            );
        }
        assert_eq!(
            store.list_by_task(TASK).await.expect("list").len(),
            before,
            "a refused request writes nothing; log: {}",
            log_path.display()
        );

        // A well-meaning agent that names the source capture and forgets the
        // marker is covered: the capture link implies it.
        let (status, text) = post_feedback(
            &state,
            &tenant,
            TASK,
            body(mockup(serde_json::json!({
                "derived": null,
                "sourceCapture": { "screen": "fixture-settings", "src": "assets/captures/fixture-settings.png" }
            }))),
        )
        .await;
        log.push_str(&format!("capture without marker: {status} {text}\n"));
        std::fs::write(&log_path, &log).expect("write log");
        assert_eq!(status, StatusCode::OK, "log: {}", log_path.display());
        let implied: CreateFeedbackResponse = serde_json::from_str(&text).expect("created");
        let row = store
            .get(parse_feedback_id(&implied.id).expect("id"))
            .await
            .expect("read")
            .expect("row");
        assert_eq!(
            row.attachments.as_ref().expect("stored attachments")[0]["derived"]["disclaimer"],
            DERIVED_MOCKUP_DISCLAIMER,
            "the stored row carries the implied marker; log: {}",
            log_path.display()
        );
    }
}
