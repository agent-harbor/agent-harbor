// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenTelemetry exporter health over REST (OpenTelemetry-Observability-Export
//! milestone M5):
//!
//! - `GET /api/v1/telemetry/otel/status` → [`TelemetryOtelStatusResponse`]:
//!   the server's own `[telemetry.otel]` table and the status every exporter
//!   on this host reports (the daemon, each recorder, each `llm-api-proxy`),
//!   exactly the document `ah telemetry status --json` prints
//!   ([`ah_otel::status::status_document`]) in the REST API's camelCase;
//! - `POST /api/v1/telemetry/otel/test-export` → [`TelemetryOtelTestExportResponse`]:
//!   the canary self-test of `ah telemetry test-export`
//!   ([`ah_otel::self_test::test_export`]) against the server's own table.
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "REST and WebUI
//! Diagnostic Surface"; `specs/REST-Service/API.md` § "OpenTelemetry Export
//! Health".
//!
//! **Authorization.** Both routes describe and drive the *host's* exporters:
//! the status lists every exporter process on the host (whatever repository
//! or organization its session belongs to) and the self-test sends traffic to
//! the host's configured collector with the host's credentials. They follow
//! the posture of the admin-gated config reload (`POST /api/v1/config/reload`)
//! and its host-scoped `servers` subsystem: an administrator
//! ([`crate::handlers::config_reload::principal_is_admin`]) on a single-tenant
//! server — where the local owner is one — and only a **platform
//! administrator** on a multi-tenant server, where an organization's
//! administrator does not administer the host. A refusal is `403` and is
//! audit-logged. Neither route is in the task-scoped SDK token's allowlist.
//!
//! **What is returned.** Counters, presets, protocols and endpoints (which
//! `[telemetry.otel]` validation guarantees carry no user-info). Never a
//! header, a credential value, or the self-test's canary: the status files
//! hold none, and the self-test outcome carries only the canary's redaction
//! count.

use std::collections::BTreeMap;
use std::time::Duration;

use ah_local_db::TenantContext;
use ah_otel::status::{ConfiguredExporter, StatusDocument};
use ah_rest_api_contract::{
    TelemetryOtelConfigured, TelemetryOtelDroppedCount, TelemetryOtelProcess,
    TelemetryOtelStatusResponse, TelemetryOtelTestExportRequest, TelemetryOtelTestExportResponse,
    TelemetryOtelTotals,
};
use axum::{Extension, Json, extract::State};

use crate::DeploymentMode;
use crate::config::ServerConfig;
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::security_audit::SecurityAuditLogger;
use crate::state::AppState;

/// The status route.
pub const STATUS_PATH: &str = "/api/v1/telemetry/otel/status";
/// The self-test route.
pub const TEST_EXPORT_PATH: &str = "/api/v1/telemetry/otel/test-export";

/// The component the self-test's dedicated exporter reports status as, so
/// the run is visible (and distinguishable from the daemon's own exporter) in
/// the status it leaves behind.
pub const TEST_EXPORT_COMPONENT: &str = "ah-server-test-export";

/// The self-test's collector wait when the request names none.
const DEFAULT_TEST_EXPORT_TIMEOUT: Duration = Duration::from_secs(15);
/// The longest collector wait a request may ask for: the request holds an
/// HTTP connection and the self-test lock for this long.
const MAX_TEST_EXPORT_TIMEOUT_SECS: u64 = 60;

/// One self-test at a time per server process: each run starts an exporter
/// thread and sends traffic to the collector, so a burst of requests must
/// not multiply either.
static TEST_EXPORT_RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The environment the routes read: [`ServerConfig::telemetry_environment`],
/// else the process environment.
fn environment(config: &ServerConfig) -> impl Fn(&str) -> Option<String> + Send + 'static {
    let fixed: Option<BTreeMap<String, String>> = config.telemetry_environment.clone();
    move |name: &str| match &fixed {
        Some(map) => map.get(name).cloned(),
        None => ah_proc_contain::server_secrets::var(name).ok(),
    }
}

/// The server's own table: the `AH_TELEMETRY_OTEL` of its environment. The
/// embedding daemon discards an inherited value at startup and exports the
/// table of the host's own layers there
/// (`ah_cli::telemetry::export_daemon_launch_env`), so this is the host's
/// configuration, not a launcher's. `Err`: the value is not a table.
fn own_table(
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<ah_config_types::telemetry::OtelConfig>, String> {
    match lookup(ah_otel::TELEMETRY_OTEL_ENV).filter(|value| !value.trim().is_empty()) {
        None => Ok(None),
        Some(json) => serde_json::from_str(&json)
            .map(Some)
            .map_err(|error| format!("{}: {error}", ah_otel::TELEMETRY_OTEL_ENV)),
    }
}

/// Refuse (`403`, audit-logged) a caller who may not administer this host's
/// exporters (see the module documentation).
async fn authorize(
    state: &AppState,
    tenant_ctx: &TenantContext,
    principal: &AuthenticatedTenantPrincipal,
    path: &str,
    action: &str,
) -> ServerResult<()> {
    let denial = if !crate::handlers::config_reload::principal_is_admin(principal) {
        Some("OpenTelemetry export health requires an administrator")
    } else if state.config.deployment_mode == DeploymentMode::MultiTenant
        && principal.role.as_deref() != Some("platform_admin")
    {
        Some("OpenTelemetry export health requires a platform administrator")
    } else {
        None
    };
    let Some(reason) = denial else {
        return Ok(());
    };
    let subject = principal.user_id.as_deref().unwrap_or("anonymous");
    let logger = SecurityAuditLogger::new(&state.db, tenant_ctx);
    let _ = logger.log_authz_failure("unknown", subject, path, action, reason).await;
    Err(ServerError::Forbidden(reason.to_string()))
}

/// The status document for environment `lookup`, as the REST contract
/// carries it.
pub fn status_response(
    lookup: &dyn Fn(&str) -> Option<String>,
) -> ServerResult<TelemetryOtelStatusResponse> {
    let without_table = |name: &str| {
        if name == ah_otel::TELEMETRY_OTEL_ENV {
            None
        } else {
            lookup(name)
        }
    };
    let (own, table_error) = match own_table(lookup) {
        Ok(own) => (own, None),
        Err(error) => (None, Some(error)),
    };
    let mut document = ah_otel::status::status_document(own.as_ref(), &without_table)
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    if let Some(error) = table_error {
        document.configured = Some(ConfiguredExporter {
            source: "configuration".into(),
            error: Some(error),
            ..ConfiguredExporter::default()
        });
    }
    Ok(to_response(document))
}

fn to_response(document: StatusDocument) -> TelemetryOtelStatusResponse {
    let totals = document.report.totals;
    TelemetryOtelStatusResponse {
        configured: document.configured.map(|configured| TelemetryOtelConfigured {
            enabled: configured.enabled,
            preset: configured.preset,
            protocol: configured.protocol,
            endpoint: configured.endpoint,
            source: configured.source,
            error: configured.error,
        }),
        processes: document
            .report
            .processes
            .into_iter()
            .map(|process| {
                let state = if process.active {
                    "active"
                } else if process.stale {
                    "stale"
                } else {
                    "stopped"
                };
                let status = process.status;
                TelemetryOtelProcess {
                    component: status.component,
                    pid: status.pid,
                    instance: status.instance,
                    preset: status.preset,
                    protocol: status.protocol,
                    endpoint: status.endpoint,
                    started_at_unix_ms: status.started_at_unix_ms,
                    updated_at_unix_ms: status.updated_at_unix_ms,
                    state: state.to_string(),
                    queue_depth: status.queue_depth,
                    max_queue_size: status.max_queue_size,
                    exported_spans: status.exported_spans,
                    exported_metric_points: status.exported_metric_points,
                    dropped_items: status.dropped_items,
                    dropped: status
                        .dropped
                        .into_iter()
                        .map(|dropped| TelemetryOtelDroppedCount {
                            signal: dropped.signal,
                            reason: dropped.reason,
                            count: dropped.count,
                        })
                        .collect(),
                    redactions_applied: status.redactions_applied,
                }
            })
            .collect(),
        totals: TelemetryOtelTotals {
            active_exporters: totals.active_exporters,
            queue_depth: totals.queue_depth,
            exported_spans: totals.exported_spans,
            exported_metric_points: totals.exported_metric_points,
            dropped_items: totals.dropped_items,
            redactions_applied: totals.redactions_applied,
        },
    }
}

/// `GET /api/v1/telemetry/otel/status`.
#[utoipa::path(
    get,
    path = "/api/v1/telemetry/otel/status",
    responses(
        (status = 200, description = "The server's exporter table and every exporter's status on this host", body = TelemetryOtelStatusResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Caller does not administer this host's exporters")
    ),
    tag = "telemetry"
)]
pub async fn get_otel_status(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
) -> ServerResult<Json<TelemetryOtelStatusResponse>> {
    authorize(
        &state,
        &tenant_ctx,
        &principal,
        STATUS_PATH,
        "telemetry.otel.status",
    )
    .await?;
    let lookup = environment(&state.config);
    // Reading (and pruning) the status directory is file I/O.
    let response = tokio::task::spawn_blocking(move || status_response(&lookup))
        .await
        .map_err(|error| ServerError::Internal(format!("telemetry status task: {error}")))??;
    Ok(Json(response))
}

/// `POST /api/v1/telemetry/otel/test-export`.
#[utoipa::path(
    post,
    path = "/api/v1/telemetry/otel/test-export",
    request_body = TelemetryOtelTestExportRequest,
    responses(
        (status = 200, description = "The self-test ran; `ok` says whether the collector accepted the trace and the canary was replaced", body = TelemetryOtelTestExportResponse),
        (status = 400, description = "Malformed request"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Caller does not administer this host's exporters"),
        (status = 409, description = "No [telemetry.otel] table is configured, or a self-test is already running"),
        (status = 422, description = "The table cannot export (validation error or a missing credential variable)")
    ),
    tag = "telemetry"
)]
pub async fn post_otel_test_export(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    body: Option<Json<TelemetryOtelTestExportRequest>>,
) -> ServerResult<Json<TelemetryOtelTestExportResponse>> {
    authorize(
        &state,
        &tenant_ctx,
        &principal,
        TEST_EXPORT_PATH,
        "telemetry.otel.test_export",
    )
    .await?;
    let request = body.map(|Json(request)| request).unwrap_or_default();
    let timeout = match request.timeout_secs {
        None => DEFAULT_TEST_EXPORT_TIMEOUT,
        Some(secs @ 1..=MAX_TEST_EXPORT_TIMEOUT_SECS) => Duration::from_secs(secs),
        Some(_) => {
            return Err(ServerError::BadRequest(format!(
                "timeoutSecs must be between 1 and {MAX_TEST_EXPORT_TIMEOUT_SECS}"
            )));
        }
    };
    let Ok(_running) = TEST_EXPORT_RUNNING.try_lock() else {
        return Err(ServerError::Conflict(
            "an OpenTelemetry export self-test is already running".into(),
        ));
    };
    let lookup = environment(&state.config);
    let table = own_table(&lookup)
        .map_err(ServerError::UnprocessableEntity)?
        .ok_or_else(|| ServerError::Conflict("no [telemetry.otel] table is configured".into()))?;
    let outcome = ah_otel::self_test::test_export(&table, TEST_EXPORT_COMPONENT, &lookup, timeout)
        .await
        .map_err(|error| ServerError::UnprocessableEntity(error.to_string()))?;
    let verdict = outcome.verdict();
    Ok(Json(TelemetryOtelTestExportResponse {
        ok: verdict.is_ok(),
        accepted: outcome.accepted(),
        canary_replaced: outcome.canary_replaced(),
        endpoint: outcome.endpoint,
        preset: outcome.preset,
        exported_spans: outcome.exported_spans,
        expected_spans: ah_otel::self_test::SYNTHETIC_SPANS,
        exported_metric_points: outcome.exported_metric_points,
        dropped_items: outcome.dropped_items,
        canary_redactions: outcome.canary_redactions as u64,
        trace_id: outcome.trace_id,
        error: verdict.err().map(|error| error.to_string()),
    }))
}
