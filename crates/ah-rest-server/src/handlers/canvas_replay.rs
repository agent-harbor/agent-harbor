// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Infinite-Canvas Multi-Session Replay REST API (`ICSR-AREQ10`):
//!
//! - `POST /api/v1/replay/canvas/build` — asynchronous (or optional `wait: true`)
//!   multi-session / campaign indexing from local `{recordings_dir}` using
//!   `ah-canvas-replay` (`directory` or single-file `.ahrc`).
//! - `GET  /api/v1/replay/canvas/{bundle_id}/status` — poll build job status.
//! - `GET  /api/v1/replay/canvas/{bundle_id}/manifest` — serve
//!   `replay-manifest.json` with tenant isolation checks.
//! - `GET  /api/v1/replay/canvas/{bundle_id}/chunks/{*path}` — serve binary
//!   `AHCF` chunks, Far-LOD `AHTP` throughput series, or single-file `.ahrc`
//!   containers honoring HTTP `Range` (`206 Partial Content` / `416 Range Not
//!   Satisfiable`), `Accept-Ranges: bytes`, immutable caching headers, and
//!   strict tenant ownership enforcement.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

use ah_canvas_replay::{
    AhrcReader, BuildOptions, CompressionKind, ContainerMode, CurationConfig, RedactionConfig,
    VtIndexConfig, build_replay_bundle, serialize_manifest_json,
};
use ah_local_db::TenantContext;
use axum::{
    Extension, Json,
    body::Body,
    extract::{Path as AxumPath, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{SecondsFormat, Utc};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};

use crate::ServerResult;
use crate::ahr_events::is_safe_session_id_component;
use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::handlers::sessions::require_tenant_session_row;
use crate::session_deletion::recording_marked_deleted;
use crate::state::AppState;
use ah_rest_api_contract::FilterQuery;

const BUNDLES_SUBDIR: &str = "canvas-replay-bundles";
const BUNDLE_META_FILE: &str = "bundle-meta.json";
const IMMUTABLE_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";
const MANIFEST_CACHE_CONTROL: &str = "private, max-age=60";

/// Lifecycle status of a server-side canvas replay bundle build job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanvasReplayBuildStatus {
    Building,
    Ready,
    Failed,
}

/// Persistent metadata record describing one tenant-owned canvas replay bundle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanvasReplayBundleRecord {
    pub bundle_id: String,
    pub tenant_id: String,
    pub status: CanvasReplayBuildStatus,
    pub mode: ContainerMode,
    pub bundle_root: PathBuf,
    pub ahrc_path: Option<PathBuf>,
    pub session_ids: Vec<String>,
    pub title: Option<String>,
    pub campaign_id: Option<String>,
    pub created_at: String,
    pub error: Option<String>,
}

/// In-memory + on-disk registry of tenant-owned canvas replay bundles.
#[derive(Debug, Default)]
pub struct CanvasReplayStore {
    bundles: DashMap<String, CanvasReplayBundleRecord>,
}

impl CanvasReplayStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, record: CanvasReplayBundleRecord) {
        self.bundles.insert(record.bundle_id.clone(), record);
    }

    pub fn get(&self, bundle_id: &str) -> Option<CanvasReplayBundleRecord> {
        self.bundles.get(bundle_id).map(|r| r.clone())
    }

    pub fn update_status(
        &self,
        bundle_id: &str,
        status: CanvasReplayBuildStatus,
        error: Option<String>,
    ) {
        if let Some(mut entry) = self.bundles.get_mut(bundle_id) {
            entry.status = status;
            entry.error = error;
        }
    }
}

/// Request body for `POST /api/v1/replay/canvas/build`.
#[derive(Debug, Default, Deserialize)]
pub struct BuildCanvasReplayRequest {
    /// Optional explicit bundle ID (`[A-Za-z0-9._-]`, 1..=128 chars).
    pub bundle_id: Option<String>,
    /// Optional human-readable replay title.
    pub title: Option<String>,
    /// Optional Fleet Campaign identifier for labeling / provenance.
    pub campaign_id: Option<String>,
    /// Explicit session IDs to index. When omitted or empty, indexes all
    /// locally-held recordings accessible to the authenticated tenant.
    #[serde(default)]
    pub session_ids: Vec<String>,
    /// Container packaging mode (`"directory"` | `"single_file"` | `"ahrc"`).
    /// Defaults to `"directory"`.
    pub mode: Option<String>,
    /// Frame chunk compression codec (`"gzip"` | `"zstd"` | `"none"`).
    /// Defaults to `"gzip"` for zero-dependency browser `DecompressionStream`.
    pub compression: Option<String>,
    /// Apply deterministic secret/hostname redaction (default: `false` for
    /// authenticated private WebUI replays; set `true` for shareable exports).
    #[serde(default)]
    pub redact: bool,
    /// When `true`, await bundle indexing before returning `200 OK`; otherwise
    /// index asynchronously and return `202 Accepted`.
    #[serde(default)]
    pub wait: bool,
}

/// Response body returned by `POST /api/v1/replay/canvas/build` and
/// `GET /api/v1/replay/canvas/{bundle_id}/status`.
#[derive(Debug, Serialize, Deserialize)]
pub struct CanvasReplayBuildResponse {
    pub bundle_id: String,
    pub status: CanvasReplayBuildStatus,
    pub mode: ContainerMode,
    pub session_count: usize,
    pub manifest_url: String,
    pub chunks_base_url: String,
    pub status_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahrc_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CanvasReplayBuildResponse {
    fn from_record(rec: &CanvasReplayBundleRecord) -> Self {
        let id = &rec.bundle_id;
        let ahrc_url = if rec.mode == ContainerMode::SingleFile {
            Some(format!("/api/v1/replay/canvas/{id}/chunks/bundle.ahrc"))
        } else {
            None
        };
        Self {
            bundle_id: rec.bundle_id.clone(),
            status: rec.status.clone(),
            mode: rec.mode,
            session_count: rec.session_ids.len(),
            manifest_url: format!("/api/v1/replay/canvas/{id}/manifest"),
            chunks_base_url: format!("/api/v1/replay/canvas/{id}/chunks"),
            status_url: format!("/api/v1/replay/canvas/{id}/status"),
            ahrc_url,
            error: rec.error.clone(),
        }
    }
}

/// Validate a bundle ID as a single safe ASCII identifier component.
pub(crate) fn is_valid_bundle_id(bundle_id: &str) -> bool {
    if bundle_id.is_empty() || bundle_id.len() > 128 {
        return false;
    }
    if bundle_id == "." || bundle_id == ".." {
        return false;
    }
    bundle_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

/// Sanitize a wildcard chunk path into a strictly relative normalized `PathBuf`,
/// rejecting any path traversal (`..`), absolute paths, backslashes, or NULs.
pub(crate) fn sanitize_relative_chunk_path(raw: &str) -> Result<PathBuf, ServerError> {
    let trimmed = raw.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains('\\') {
        return Err(ServerError::BadRequest(format!(
            "invalid chunk path: {raw}"
        )));
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ServerError::BadRequest(format!(
                    "unsafe chunk path component: {raw}"
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(ServerError::BadRequest("empty chunk path".into()));
    }
    Ok(clean)
}

/// Parsed single HTTP byte range `[start, end_inclusive]` within `total_len`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParsedByteRange {
    /// Full content (no `Range` header present).
    Full,
    /// Valid single inclusive byte range `(start, end_inclusive)`.
    Partial { start: u64, end_inclusive: u64 },
    /// Unsatisfiable or malformed byte range -> `416 Range Not Satisfiable`.
    Unsatisfiable,
}

/// Parse an HTTP `Range: bytes=...` header (RFC 9110 §14.1.2) for a resource of
/// `total_len` bytes.
pub(crate) fn parse_http_byte_range(headers: &HeaderMap, total_len: u64) -> ParsedByteRange {
    let Some(raw_val) = headers.get(header::RANGE) else {
        return ParsedByteRange::Full;
    };
    let Ok(spec) = raw_val.to_str() else {
        return ParsedByteRange::Unsatisfiable;
    };
    let Some(range_list) = spec.trim().strip_prefix("bytes=") else {
        return ParsedByteRange::Unsatisfiable;
    };
    // Multi-range requests are rejected cleanly with 416 or handled as single range only.
    let first = range_list.trim();
    if first.is_empty() || first.contains(',') {
        return ParsedByteRange::Unsatisfiable;
    }
    let Some((start_str, end_str)) = first.split_once('-') else {
        return ParsedByteRange::Unsatisfiable;
    };
    if total_len == 0 {
        return ParsedByteRange::Unsatisfiable;
    }

    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() {
        // Suffix byte range: `bytes=-N`
        let Ok(suffix) = end_str.parse::<u64>() else {
            return ParsedByteRange::Unsatisfiable;
        };
        if suffix == 0 {
            return ParsedByteRange::Unsatisfiable;
        }
        let start = total_len.saturating_sub(suffix);
        return ParsedByteRange::Partial {
            start,
            end_inclusive: total_len - 1,
        };
    }

    let Ok(start) = start_str.parse::<u64>() else {
        return ParsedByteRange::Unsatisfiable;
    };
    if start >= total_len {
        return ParsedByteRange::Unsatisfiable;
    }

    if end_str.is_empty() {
        // Open-ended byte range: `bytes=N-`
        return ParsedByteRange::Partial {
            start,
            end_inclusive: total_len - 1,
        };
    }

    let Ok(parsed_end) = end_str.parse::<u64>() else {
        return ParsedByteRange::Unsatisfiable;
    };
    if parsed_end < start {
        return ParsedByteRange::Unsatisfiable;
    }
    let end_inclusive = parsed_end.min(total_len - 1);
    ParsedByteRange::Partial {
        start,
        end_inclusive,
    }
}

fn recording_roots(state: &AppState) -> Vec<PathBuf> {
    [
        state.config.recordings_dir.as_ref(),
        state.config.local_recordings_dir.as_ref(),
    ]
    .into_iter()
    .flatten()
    .cloned()
    .collect()
}

fn bundles_storage_dir(state: &AppState, tenant_id: &str) -> Result<PathBuf, ServerError> {
    let base = state
        .config
        .recordings_dir
        .as_ref()
        .or(state.config.local_recordings_dir.as_ref())
        .ok_or_else(|| {
            ServerError::ServiceUnavailable("recordings_dir not configured on this server".into())
        })?;
    Ok(base.join(BUNDLES_SUBDIR).join(tenant_id))
}

fn locate_session_recording(roots: &[PathBuf], session_id: &str) -> Option<PathBuf> {
    for root in roots {
        if recording_marked_deleted(root, session_id) {
            continue;
        }
        let dir = root.join(session_id);
        if dir.is_dir() && dir.join(ah_core::SESSION_RECORDING_AHR_FILE_NAME).is_file() {
            return Some(dir);
        }
        let single_ahr = root.join(format!("{session_id}.ahr"));
        if single_ahr.is_file() {
            return Some(single_ahr);
        }
    }
    None
}

fn resolve_bundle_for_tenant(
    state: &AppState,
    tenant_ctx: &TenantContext,
    bundle_id: &str,
) -> ServerResult<CanvasReplayBundleRecord> {
    if !is_valid_bundle_id(bundle_id) {
        return Err(ServerError::BadRequest(format!(
            "invalid bundle_id: {bundle_id}"
        )));
    }

    let caller_tenant = tenant_ctx.org_id().as_str();

    if let Some(rec) = state.canvas_replay.get(bundle_id) {
        if rec.tenant_id != caller_tenant {
            return Err(ServerError::NotFound(format!(
                "canvas replay bundle not found: {bundle_id}"
            )));
        }
        return Ok(rec);
    }

    // Fallback: check on-disk tenant-scoped bundle directory (survives restart).
    if let Ok(tenant_dir) = bundles_storage_dir(state, caller_tenant) {
        let bundle_dir = tenant_dir.join(bundle_id);
        let meta_path = bundle_dir.join(BUNDLE_META_FILE);
        if meta_path.is_file() {
            let raw = std::fs::read(&meta_path)
                .map_err(|e| ServerError::Internal(format!("read bundle metadata: {e}")))?;
            let rec: CanvasReplayBundleRecord = serde_json::from_slice(&raw)
                .map_err(|e| ServerError::Internal(format!("parse bundle metadata: {e}")))?;
            if rec.tenant_id == caller_tenant {
                state.canvas_replay.insert(rec.clone());
                return Ok(rec);
            }
        }
    }

    Err(ServerError::NotFound(format!(
        "canvas replay bundle not found: {bundle_id}"
    )))
}

fn parse_container_mode(raw: Option<&str>) -> ServerResult<ContainerMode> {
    match raw.map(str::trim).unwrap_or("directory") {
        "" | "directory" | "dir" => Ok(ContainerMode::Directory),
        "single_file" | "single-file" | "ahrc" => Ok(ContainerMode::SingleFile),
        other => Err(ServerError::BadRequest(format!(
            "unsupported canvas replay bundle mode '{other}'; expected 'directory' or 'ahrc'"
        ))),
    }
}

fn parse_compression(raw: Option<&str>) -> ServerResult<CompressionKind> {
    match raw.map(str::trim).unwrap_or("gzip") {
        "" | "gzip" => Ok(CompressionKind::Gzip),
        "zstd" => Ok(CompressionKind::Zstd),
        "none" => Ok(CompressionKind::None),
        other => Err(ServerError::BadRequest(format!(
            "unsupported compression '{other}'; expected 'gzip', 'zstd', or 'none'"
        ))),
    }
}

fn build_byte_range_response(
    bytes: Vec<u8>,
    total_len: u64,
    range: ParsedByteRange,
    content_type: &'static str,
    cache_control: &'static str,
) -> ServerResult<Response> {
    let mut builder = Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, cache_control);

    match range {
        ParsedByteRange::Full => {
            builder = builder.status(StatusCode::OK).header(header::CONTENT_LENGTH, bytes.len());
            builder
                .body(Body::from(bytes))
                .map_err(|e| ServerError::Internal(format!("build response: {e}")))
        }
        ParsedByteRange::Partial {
            start,
            end_inclusive,
        } => {
            let content_range = format!("bytes {start}-{end_inclusive}/{total_len}");
            builder = builder
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::CONTENT_RANGE, content_range)
                .header(header::CONTENT_LENGTH, bytes.len());
            builder
                .body(Body::from(bytes))
                .map_err(|e| ServerError::Internal(format!("build 206 response: {e}")))
        }
        ParsedByteRange::Unsatisfiable => Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{total_len}"))
            .header(header::ACCEPT_RANGES, "bytes")
            .body(Body::empty())
            .map_err(|e| ServerError::Internal(format!("build 416 response: {e}"))),
    }
}

fn serve_file_with_range(
    file_path: &Path,
    headers: &HeaderMap,
    content_type: &'static str,
    cache_control: &'static str,
) -> ServerResult<Response> {
    let mut file = std::fs::File::open(file_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ServerError::NotFound(format!("chunk not found: {}", file_path.display()))
        } else {
            ServerError::Internal(format!("open chunk file: {e}"))
        }
    })?;
    let total_len = file
        .metadata()
        .map_err(|e| ServerError::Internal(format!("stat chunk file: {e}")))?
        .len();

    let range = parse_http_byte_range(headers, total_len);
    match range {
        ParsedByteRange::Unsatisfiable => {
            build_byte_range_response(Vec::new(), total_len, range, content_type, cache_control)
        }
        ParsedByteRange::Full => {
            let mut buf = Vec::with_capacity(usize::try_from(total_len).unwrap_or(0));
            file.read_to_end(&mut buf)
                .map_err(|e| ServerError::Internal(format!("read chunk file: {e}")))?;
            build_byte_range_response(buf, total_len, range, content_type, cache_control)
        }
        ParsedByteRange::Partial {
            start,
            end_inclusive,
        } => {
            let len = end_inclusive - start + 1;
            let len_usize = usize::try_from(len)
                .map_err(|_| ServerError::BadRequest("requested range too large".into()))?;
            file.seek(SeekFrom::Start(start))
                .map_err(|e| ServerError::Internal(format!("seek chunk file: {e}")))?;
            let mut buf = vec![0u8; len_usize];
            file.read_exact(&mut buf)
                .map_err(|e| ServerError::Internal(format!("read chunk range: {e}")))?;
            build_byte_range_response(buf, total_len, range, content_type, cache_control)
        }
    }
}

fn serve_slice_with_range(
    full_bytes: Vec<u8>,
    headers: &HeaderMap,
    content_type: &'static str,
    cache_control: &'static str,
) -> ServerResult<Response> {
    let total_len = full_bytes.len() as u64;
    let range = parse_http_byte_range(headers, total_len);
    match range {
        ParsedByteRange::Unsatisfiable => {
            build_byte_range_response(Vec::new(), total_len, range, content_type, cache_control)
        }
        ParsedByteRange::Full => {
            build_byte_range_response(full_bytes, total_len, range, content_type, cache_control)
        }
        ParsedByteRange::Partial {
            start,
            end_inclusive,
        } => {
            let s = usize::try_from(start)
                .map_err(|_| ServerError::BadRequest("range start overflow".into()))?;
            let e = usize::try_from(end_inclusive + 1)
                .map_err(|_| ServerError::BadRequest("range end overflow".into()))?;
            let slice = full_bytes[s..e].to_vec();
            build_byte_range_response(slice, total_len, range, content_type, cache_control)
        }
    }
}

/// `POST /api/v1/replay/canvas/build` — kick off asynchronous (or `wait: true`)
/// multi-session replay bundle indexing from local `{recordings_dir}`.
pub async fn build_canvas_replay_bundle(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(req): Json<BuildCanvasReplayRequest>,
) -> ServerResult<Response> {
    let roots = recording_roots(&state);
    if roots.is_empty() {
        return Err(ServerError::ServiceUnavailable(
            "recordings_dir not configured on this server".into(),
        ));
    }

    let mode = parse_container_mode(req.mode.as_deref())?;
    let compression = parse_compression(req.compression.as_deref())?;

    let bundle_id = match req.bundle_id {
        Some(ref id) if !id.trim().is_empty() => {
            let trimmed = id.trim().to_owned();
            if !is_valid_bundle_id(&trimmed) {
                return Err(ServerError::BadRequest(format!(
                    "invalid bundle_id '{trimmed}': must match [A-Za-z0-9._-] (1..=128 chars)"
                )));
            }
            trimmed
        }
        _ => format!("cr-{}", uuid::Uuid::new_v4().simple()),
    };

    let caller_tenant = tenant_ctx.org_id().as_str().to_owned();
    if let Some(existing) = state.canvas_replay.get(&bundle_id) {
        if existing.tenant_id != caller_tenant {
            return Err(ServerError::Conflict(format!(
                "bundle_id already exists: {bundle_id}"
            )));
        }
    }

    let is_multi_tenant = state.config.deployment_mode == DeploymentMode::MultiTenant;

    // Resolve authorized session recording inputs.
    let mut resolved_session_ids: Vec<String> = Vec::new();
    let mut input_paths: Vec<PathBuf> = Vec::new();

    if !req.session_ids.is_empty() {
        for raw_sid in &req.session_ids {
            let sid = raw_sid.trim();
            if !is_safe_session_id_component(sid) {
                return Err(ServerError::BadRequest(format!(
                    "unsafe session id path component: {sid}"
                )));
            }
            if is_multi_tenant {
                require_tenant_session_row(&state, &tenant_ctx, sid).await?;
            }
            let Some(path) = locate_session_recording(&roots, sid) else {
                return Err(ServerError::NotFound(format!(
                    "recording not held locally for session: {sid}"
                )));
            };
            resolved_session_ids.push(sid.to_owned());
            input_paths.push(path);
        }
    } else if is_multi_tenant {
        let sessions = state
            .session_store
            .list_sessions_for_tenant(&FilterQuery::default(), &caller_tenant, false)
            .await
            .map_err(|e| ServerError::Internal(format!("list tenant sessions: {e}")))?;
        for s in sessions {
            if is_safe_session_id_component(&s.id) {
                if let Some(path) = locate_session_recording(&roots, &s.id) {
                    resolved_session_ids.push(s.id);
                    input_paths.push(path);
                }
            }
        }
    } else {
        // Single-user local daemon: scan recordings_dir for session directories / `.ahr` files.
        let mut seen = std::collections::BTreeSet::new();
        for root in &roots {
            let Ok(entries) = std::fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if name == BUNDLES_SUBDIR || name == "agentharborfs-snapshots" {
                    continue;
                }
                if path.is_dir() && path.join(ah_core::SESSION_RECORDING_AHR_FILE_NAME).is_file() {
                    if !recording_marked_deleted(root, &name) && seen.insert(name.clone()) {
                        resolved_session_ids.push(name);
                        input_paths.push(path);
                    }
                } else if path.is_file() && name.ends_with(".ahr") {
                    let sid = name.trim_end_matches(".ahr").to_owned();
                    if is_safe_session_id_component(&sid) && seen.insert(sid.clone()) {
                        resolved_session_ids.push(sid);
                        input_paths.push(path);
                    }
                }
            }
        }
    }

    if input_paths.is_empty() {
        return Err(ServerError::NotFound(
            "no local session recordings found to index".into(),
        ));
    }

    let tenant_bundles_dir = bundles_storage_dir(&state, &caller_tenant)?;
    let bundle_root = tenant_bundles_dir.join(&bundle_id);
    std::fs::create_dir_all(&bundle_root)
        .map_err(|e| ServerError::Internal(format!("create bundle directory: {e}")))?;

    let ahrc_path = (mode == ContainerMode::SingleFile).then(|| bundle_root.join("bundle.ahrc"));
    let out_path = ahrc_path.clone().unwrap_or_else(|| bundle_root.clone());

    let created_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    let record = CanvasReplayBundleRecord {
        bundle_id: bundle_id.clone(),
        tenant_id: caller_tenant,
        status: CanvasReplayBuildStatus::Building,
        mode,
        bundle_root: bundle_root.clone(),
        ahrc_path,
        session_ids: resolved_session_ids,
        title: req.title.clone(),
        campaign_id: req.campaign_id.clone(),
        created_at,
        error: None,
    };
    state.canvas_replay.insert(record.clone());

    let curation = if req.redact {
        CurationConfig::default()
    } else {
        CurationConfig {
            redaction: RedactionConfig::none(),
            ..CurationConfig::default()
        }
    };
    let build_options = BuildOptions {
        bundle_id: Some(bundle_id.clone()),
        title: req
            .title
            .or_else(|| req.campaign_id.as_ref().map(|cid| format!("Campaign {cid} Replay"))),
        mode,
        index: VtIndexConfig {
            compression,
            ..VtIndexConfig::default()
        },
        curation,
        ..BuildOptions::default()
    };

    let store = state.canvas_replay.clone();
    let job_bundle_id = bundle_id.clone();
    let job_bundle_root = bundle_root.clone();
    let mut job_record = record.clone();

    let join = tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            build_replay_bundle(&input_paths, &out_path, &build_options)
        })
        .await;

        match result {
            Ok(Ok(_manifest)) => {
                job_record.status = CanvasReplayBuildStatus::Ready;
                job_record.error = None;
                if let Ok(meta_json) = serde_json::to_vec_pretty(&job_record) {
                    let _ = std::fs::write(job_bundle_root.join(BUNDLE_META_FILE), meta_json);
                }
                store.update_status(&job_bundle_id, CanvasReplayBuildStatus::Ready, None);
            }
            Ok(Err(err)) => {
                let msg = err.to_string();
                job_record.status = CanvasReplayBuildStatus::Failed;
                job_record.error = Some(msg.clone());
                if let Ok(meta_json) = serde_json::to_vec_pretty(&job_record) {
                    let _ = std::fs::write(job_bundle_root.join(BUNDLE_META_FILE), meta_json);
                }
                store.update_status(&job_bundle_id, CanvasReplayBuildStatus::Failed, Some(msg));
            }
            Err(join_err) => {
                let msg = format!("canvas replay build task panicked: {join_err}");
                store.update_status(&job_bundle_id, CanvasReplayBuildStatus::Failed, Some(msg));
            }
        }
    });

    if req.wait {
        join.await
            .map_err(|e| ServerError::Internal(format!("await canvas replay build: {e}")))?;
        let final_rec = state
            .canvas_replay
            .get(&bundle_id)
            .ok_or_else(|| ServerError::Internal("bundle record disappeared after build".into()))?;
        if final_rec.status == CanvasReplayBuildStatus::Failed {
            return Err(ServerError::Internal(
                final_rec.error.unwrap_or_else(|| "canvas replay build failed".into()),
            ));
        }
        return Ok((
            StatusCode::OK,
            Json(CanvasReplayBuildResponse::from_record(&final_rec)),
        )
            .into_response());
    }

    let current_rec = state.canvas_replay.get(&bundle_id).unwrap_or(record);
    let status_code = if current_rec.status == CanvasReplayBuildStatus::Ready {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((
        status_code,
        Json(CanvasReplayBuildResponse::from_record(&current_rec)),
    )
        .into_response())
}

/// `GET /api/v1/replay/canvas/{bundle_id}/status` — return current build job status.
pub async fn get_canvas_replay_status(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(bundle_id): AxumPath<String>,
) -> ServerResult<Response> {
    let rec = resolve_bundle_for_tenant(&state, &tenant_ctx, &bundle_id)?;
    Ok((
        StatusCode::OK,
        Json(CanvasReplayBuildResponse::from_record(&rec)),
    )
        .into_response())
}

/// `GET /api/v1/replay/canvas/{bundle_id}/manifest` — return `replay-manifest.json`
/// for a tenant-owned replay bundle.
pub async fn get_canvas_replay_manifest(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(bundle_id): AxumPath<String>,
) -> ServerResult<Response> {
    let rec = resolve_bundle_for_tenant(&state, &tenant_ctx, &bundle_id)?;
    match rec.status {
        CanvasReplayBuildStatus::Building => {
            let mut resp = (
                StatusCode::ACCEPTED,
                Json(CanvasReplayBuildResponse::from_record(&rec)),
            )
                .into_response();
            resp.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
            return Ok(resp);
        }
        CanvasReplayBuildStatus::Failed => {
            return Err(ServerError::Internal(
                rec.error.unwrap_or_else(|| "canvas replay bundle build failed".into()),
            ));
        }
        CanvasReplayBuildStatus::Ready => {}
    }

    let manifest_bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, ServerError> {
        match rec.mode {
            ContainerMode::Directory => {
                let manifest_path = rec.bundle_root.join("replay-manifest.json");
                std::fs::read(&manifest_path)
                    .map_err(|e| ServerError::Internal(format!("read replay-manifest.json: {e}")))
            }
            ContainerMode::SingleFile => {
                let ahrc_path = rec.ahrc_path.ok_or_else(|| {
                    ServerError::Internal("single-file bundle missing ahrc_path".into())
                })?;
                let reader = AhrcReader::open_file(&ahrc_path)
                    .map_err(|e| ServerError::Internal(format!("open .ahrc container: {e}")))?;
                serialize_manifest_json(reader.manifest())
                    .map_err(|e| ServerError::Internal(format!("serialize manifest: {e}")))
            }
        }
    })
    .await
    .map_err(|e| ServerError::Internal(format!("manifest read task: {e}")))??;

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, MANIFEST_CACHE_CONTROL)
        .header(header::CONTENT_LENGTH, manifest_bytes.len())
        .body(Body::from(manifest_bytes))
        .map_err(|e| ServerError::Internal(format!("build manifest response: {e}")))
}

/// `GET /api/v1/replay/canvas/{bundle_id}/chunks/{*path}` — serve binary chunk
/// or `.ahrc` container assets with full HTTP `Range` (`206 Partial Content`),
/// immutable cache headers, and tenant ownership checks.
pub async fn get_canvas_replay_chunk(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath((bundle_id, raw_path)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    let rec = resolve_bundle_for_tenant(&state, &tenant_ctx, &bundle_id)?;
    if rec.status != CanvasReplayBuildStatus::Ready {
        return Err(ServerError::NotFound(format!(
            "canvas replay bundle is not ready: {bundle_id}"
        )));
    }

    let rel_path = sanitize_relative_chunk_path(&raw_path)?;
    let rel_str = rel_path.to_string_lossy().replace('\\', "/");

    let response = tokio::task::spawn_blocking(move || -> ServerResult<Response> {
        match rec.mode {
            ContainerMode::Directory => {
                // `ChunkLoader` resolves manifest paths like `chunks/frames/foo.ahcf`
                // relative to `/api/v1/replay/canvas/{bundle_id}/manifest`, producing
                // `/api/v1/replay/canvas/{bundle_id}/chunks/frames/foo.ahcf`, so `*path`
                // arrives as `frames/foo.ahcf`. Check `{bundle_root}/chunks/{rel}`
                // first, then `{bundle_root}/{rel}` for callers that include `chunks/`.
                let candidate_under_chunks = rec.bundle_root.join("chunks").join(&rel_path);
                let candidate_direct = rec.bundle_root.join(&rel_path);
                let target = if candidate_under_chunks.is_file() {
                    candidate_under_chunks
                } else if candidate_direct.is_file() {
                    candidate_direct
                } else {
                    return Err(ServerError::NotFound(format!("chunk not found: {rel_str}")));
                };

                // Defense-in-depth canonical containment check against symlinks.
                let canonical_root = std::fs::canonicalize(&rec.bundle_root)
                    .map_err(|e| ServerError::Internal(format!("canonicalize bundle root: {e}")))?;
                let canonical_target = std::fs::canonicalize(&target)
                    .map_err(|e| ServerError::Internal(format!("canonicalize chunk path: {e}")))?;
                if !canonical_target.starts_with(&canonical_root) {
                    return Err(ServerError::BadRequest(
                        "chunk path escapes bundle root".into(),
                    ));
                }

                serve_file_with_range(
                    &canonical_target,
                    &headers,
                    "application/octet-stream",
                    IMMUTABLE_CACHE_CONTROL,
                )
            }
            ContainerMode::SingleFile => {
                let ahrc_path = rec.ahrc_path.ok_or_else(|| {
                    ServerError::Internal("single-file bundle missing ahrc_path".into())
                })?;

                // Direct `.ahrc` range streaming (e.g. `chunks/bundle.ahrc`).
                if rel_str == "bundle.ahrc" || rel_str.ends_with(".ahrc") {
                    return serve_file_with_range(
                        &ahrc_path,
                        &headers,
                        "application/octet-stream",
                        IMMUTABLE_CACHE_CONTROL,
                    );
                }

                // Individual chunk asset extracted from the `.ahrc` TOC.
                let reader = AhrcReader::open_file(&ahrc_path)
                    .map_err(|e| ServerError::Internal(format!("open .ahrc container: {e}")))?;
                let prefixed = format!("chunks/{rel_str}");
                let bytes =
                    reader.read_asset(&prefixed).or_else(|_| reader.read_asset(&rel_str)).map_err(
                        |_| ServerError::NotFound(format!("chunk not found in .ahrc: {rel_str}")),
                    )?;

                serve_slice_with_range(
                    bytes,
                    &headers,
                    "application/octet-stream",
                    IMMUTABLE_CACHE_CONTROL,
                )
            }
        }
    })
    .await
    .map_err(|e| ServerError::Internal(format!("chunk read task: {e}")))??;

    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_http_byte_range_cases() {
        let mut headers = HeaderMap::new();
        assert_eq!(parse_http_byte_range(&headers, 100), ParsedByteRange::Full);

        headers.insert(header::RANGE, HeaderValue::from_static("bytes=0-23"));
        assert_eq!(
            parse_http_byte_range(&headers, 100),
            ParsedByteRange::Partial {
                start: 0,
                end_inclusive: 23
            }
        );

        // End beyond EOF clamps per RFC 9110 §14.1.2
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=90-500"));
        assert_eq!(
            parse_http_byte_range(&headers, 100),
            ParsedByteRange::Partial {
                start: 90,
                end_inclusive: 99
            }
        );

        // Open-ended range
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=50-"));
        assert_eq!(
            parse_http_byte_range(&headers, 100),
            ParsedByteRange::Partial {
                start: 50,
                end_inclusive: 99
            }
        );

        // Suffix range
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=-10"));
        assert_eq!(
            parse_http_byte_range(&headers, 100),
            ParsedByteRange::Partial {
                start: 90,
                end_inclusive: 99
            }
        );

        // Out-of-bounds start -> 416
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=100-120"));
        assert_eq!(
            parse_http_byte_range(&headers, 100),
            ParsedByteRange::Unsatisfiable
        );

        // Reversed range -> 416
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=20-10"));
        assert_eq!(
            parse_http_byte_range(&headers, 100),
            ParsedByteRange::Unsatisfiable
        );
    }

    #[test]
    fn test_sanitize_relative_chunk_path_rejects_traversal() {
        assert_eq!(
            sanitize_relative_chunk_path("frames/sess_0000.ahcf").unwrap(),
            PathBuf::from("frames/sess_0000.ahcf")
        );
        assert!(sanitize_relative_chunk_path("../etc/passwd").is_err());
        assert!(sanitize_relative_chunk_path("frames/../../secret").is_err());
        assert!(sanitize_relative_chunk_path("frames\\bad").is_err());
        assert!(sanitize_relative_chunk_path("").is_err());
    }
}
