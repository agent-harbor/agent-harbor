// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AH2 HTTP surface for direct (no-agent) sandbox jobs.
//!
//! Spec: `specs/REST-Service/Direct-Sandbox-Launch.md`. All lifecycle logic
//! lives in [`crate::sandbox_jobs::SandboxJobManager`]; this module only maps
//! HTTP ⇄ manager calls, applies tenancy/role gates and renders the
//! Problem+JSON error model.

use std::io::{Read as _, Seek as _, SeekFrom};

use ah_local_db::TenantContext;
use ah_rest_api_contract::sandbox_jobs::{
    CreateSandboxJobRequest, SandboxCleanupRequest, SandboxCleanupResponse, SandboxJobList,
    SandboxJobState, SandboxSubstrate,
};
use axum::{
    Extension, Json,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::sandbox_jobs::SandboxJobError;
use crate::state::AppState;

/// Maximum bytes returned by one logs request.
const MAX_LOG_CHUNK: u64 = 1024 * 1024;

/// Roles that may launch/destroy jobs (spec § Authentication and authorization).
const MUTATING_ROLES: &[&str] = &["owner", "operator", "admin", "platform_admin"];

fn problem(err: &SandboxJobError) -> Response {
    let status = StatusCode::from_u16(err.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    if let SandboxJobError::Internal(detail) = err {
        tracing::error!(error = %detail, "sandbox job internal error");
    }
    let mut body = serde_json::json!({
        "type": format!("https://docs.agent-harbor.com/errors/sandbox-jobs/{}", err.code()),
        "title": status.canonical_reason().unwrap_or("error"),
        "status": err.status(),
        "detail": err.detail(),
        "code": err.code(),
    });
    if let SandboxJobError::NameConflict { existing_job_id } = err {
        body["existingJobId"] = existing_job_id.clone().into();
    }
    if let SandboxJobError::StartingPointUnavailable { key, .. } = err {
        body["startingPointKey"] = key.clone().into();
    }
    let mut resp = (status, Json(body)).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    resp
}

/// The installed manager, or the `501` every endpoint answers without one.
/// While the manager is still opening in the background (an image started by
/// an in-place hand-over), this waits for it: the sandbox-job capability only.
/// (Errors are boxed: an axum `Response` is large.)
async fn manager(
    state: &AppState,
) -> Result<std::sync::Arc<crate::sandbox_jobs::SandboxJobManager>, Box<Response>> {
    state.sandbox_jobs.get().await.flatten().ok_or_else(|| {
        Box::new(problem(&SandboxJobError::SubstrateUnavailable {
            substrate: SandboxSubstrate::LocalSandbox,
            reason: "sandbox jobs are not enabled on this server".into(),
        }))
    })
}

fn tenant_of(ctx: &TenantContext) -> String {
    ctx.org_id().as_str().to_string()
}

fn require_mutating_role(principal: &AuthenticatedTenantPrincipal) -> Result<(), Box<Response>> {
    match principal.role.as_deref() {
        Some(role) if MUTATING_ROLES.contains(&role) => Ok(()),
        _ => Err(Box::new(problem(&SandboxJobError::Forbidden(
            "launching or destroying sandbox jobs requires the owner, operator or admin role"
                .into(),
        )))),
    }
}

/// `GET /api/v1/sandbox/capabilities`.
pub async fn capabilities(State(state): State<AppState>) -> Response {
    let m = match manager(&state).await {
        Ok(m) => m,
        Err(r) => return *r,
    };
    match m.capabilities() {
        Ok(signed) => Json(signed).into_response(),
        Err(e) => problem(&SandboxJobError::Internal(format!("{e:#}"))),
    }
}

/// `POST /api/v1/sandbox-jobs`.
pub async fn create(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let m = match manager(&state).await {
        Ok(m) => m,
        Err(r) => return *r,
    };
    if let Err(r) = require_mutating_role(&principal) {
        return *r;
    }
    // Parse by hand so malformed bodies use this API's error model.
    let req: CreateSandboxJobRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return problem(&SandboxJobError::InvalidRequest {
                field: "body".into(),
                detail: e.to_string(),
            });
        }
    };
    // Same admission gate as session launches: new cost-bearing work is shed
    // under DB saturation.
    if let Some(gate) = state.admission.as_ref() {
        if matches!(
            gate.admit(ah_local_db::OperationClass::NewWork),
            ah_local_db::AdmissionDecision::Shed
        ) {
            crate::perf::count_admission_shed("new_work");
            return problem(&SandboxJobError::AdmissionShed);
        }
    }
    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty() && v.len() <= 256)
        .map(ToOwned::to_owned);
    match m.create(&tenant_of(&tenant_ctx), idempotency_key, req).await {
        Ok(outcome) => {
            let status = if outcome.replayed {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            };
            (status, Json(outcome.job)).into_response()
        }
        Err(e) => problem(&e),
    }
}

/// `GET /api/v1/sandbox-jobs/{job}`.
pub async fn get(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(job): Path<String>,
) -> Response {
    let m = match manager(&state).await {
        Ok(m) => m,
        Err(r) => return *r,
    };
    match m.get(&tenant_of(&tenant_ctx), &job) {
        Ok(job) => Json(job).into_response(),
        Err(e) => problem(&e),
    }
}

/// `GET /api/v1/sandbox-jobs` — `label` may repeat, so the query is parsed by
/// hand rather than through a struct extractor.
pub async fn list(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Response {
    let m = match manager(&state).await {
        Ok(m) => m,
        Err(r) => return *r,
    };
    let mut labels = Vec::new();
    let mut state_filter = None;
    let mut substrate = None;
    let mut include_tombstones = false;
    for (k, v) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        let bad = |detail: String| {
            problem(&SandboxJobError::InvalidRequest {
                field: k.to_string(),
                detail,
            })
        };
        match k.as_ref() {
            "label" => match v.split_once('=') {
                Some((lk, lv)) => labels.push((lk.to_string(), lv.to_string())),
                None => return bad("must be <key>=<value>".into()),
            },
            "state" => match v.parse::<SandboxJobState>() {
                Ok(s) => state_filter = Some(s),
                Err(e) => return bad(e),
            },
            "substrate" => match v.parse::<SandboxSubstrate>() {
                Ok(s) => substrate = Some(s),
                Err(e) => return bad(e),
            },
            "includeTombstones" => include_tombstones = v == "true",
            _ => {}
        }
    }
    Json(SandboxJobList {
        items: m.list(
            &tenant_of(&tenant_ctx),
            &labels,
            state_filter,
            substrate,
            include_tombstones,
        ),
    })
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct DestroyQuery {
    wait: Option<bool>,
}

/// `DELETE /api/v1/sandbox-jobs/{job}`.
pub async fn destroy(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(job): Path<String>,
    axum::extract::Query(q): axum::extract::Query<DestroyQuery>,
) -> Response {
    let m = match manager(&state).await {
        Ok(m) => m,
        Err(r) => return *r,
    };
    if let Err(r) = require_mutating_role(&principal) {
        return *r;
    }
    let wait = q.wait.unwrap_or(true);
    match m.destroy(&tenant_of(&tenant_ctx), &job, wait).await {
        Ok(job) => {
            let status = if job.state == SandboxJobState::Destroyed {
                StatusCode::OK
            } else {
                StatusCode::ACCEPTED
            };
            (status, Json(job)).into_response()
        }
        Err(e) => problem(&e),
    }
}

#[derive(Debug, Deserialize)]
pub struct LogsQuery {
    stream: Option<String>,
    offset: Option<u64>,
}

/// `GET /api/v1/sandbox-jobs/{job}/logs`.
pub async fn logs(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(job): Path<String>,
    axum::extract::Query(q): axum::extract::Query<LogsQuery>,
) -> Response {
    let m = match manager(&state).await {
        Ok(m) => m,
        Err(r) => return *r,
    };
    let stream = q.stream.unwrap_or_else(|| "stdout".into());
    let path = match m.log_path(&tenant_of(&tenant_ctx), &job, &stream) {
        Ok(p) => p,
        Err(e) => return problem(&e),
    };
    let offset = q.offset.unwrap_or(0);
    let read = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
        let mut f = match std::fs::File::open(&path) {
            Ok(f) => f,
            // Not yet created (job still starting) or already reaped.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        f.seek(SeekFrom::Start(offset))?;
        let mut buf = Vec::new();
        f.take(MAX_LOG_CHUNK).read_to_end(&mut buf)?;
        Ok(buf)
    })
    .await;
    match read {
        Ok(Ok(bytes)) => {
            let next = offset + bytes.len() as u64;
            let mut resp = (StatusCode::OK, bytes).into_response();
            let h = resp.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            );
            if let Ok(v) = HeaderValue::from_str(&next.to_string()) {
                h.insert("x-ah-log-next-offset", v);
            }
            resp
        }
        Ok(Err(e)) => problem(&SandboxJobError::Internal(format!("reading log: {e}"))),
        Err(e) => problem(&SandboxJobError::Internal(format!(
            "log reader panicked: {e}"
        ))),
    }
}

/// `POST /api/v1/sandbox-jobs/cleanup`.
pub async fn cleanup(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> Response {
    let m = match manager(&state).await {
        Ok(m) => m,
        Err(r) => return *r,
    };
    if let Err(r) = require_mutating_role(&principal) {
        return *r;
    }
    let req: SandboxCleanupRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return problem(&SandboxJobError::InvalidRequest {
                field: "body".into(),
                detail: e.to_string(),
            });
        }
    };
    match m.cleanup_token(&tenant_of(&tenant_ctx), &req.cleanup_token).await {
        Ok(outcome) => Json(SandboxCleanupResponse { outcome }).into_response(),
        Err(e) => problem(&e),
    }
}
