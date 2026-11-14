// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenTelemetry-Observability-Export M5: the exporter health routes over
//! real HTTP (`specs/OpenTelemetry-Observability-Export.md` § "REST and WebUI
//! Diagnostic Surface").
//!
//! - `otel_status_reports_the_exporters_real_counters_and_no_credentials`:
//!   two real exporters (one against a healthy collector, one against a
//!   collector that refuses every export) write their status files;
//!   `GET /api/v1/telemetry/otel/status` reports exactly their counters —
//!   exported spans and metric points, drops by reason, redactions — and the
//!   server's own table, and never the credential its table references.
//! - `otel_test_export_reaches_a_local_collector_and_replaces_the_canary`:
//!   `POST /api/v1/telemetry/otel/test-export` sends the synthetic trace to
//!   the configured collector (2xx, with the table's credential header), the
//!   canary is replaced before serialization and appears neither at the
//!   collector nor in the response; with no table the route is `409`.
//! - `otel_health_routes_refuse_callers_who_do_not_administer_the_host`:
//!   an unauthenticated caller is `401`; on a multi-tenant server an
//!   organization's owner, admin or operator is `403` and the platform
//!   administrator is served; a viewer is refused and the refusal is
//!   audit-logged.
//!
//! Mocks, and why: `ah_otel::test_support::OtlpHttpReceiver`, an in-process
//! OTLP/HTTP collector — what the assertions are about is what a collector
//! receives, and tests never contact a real vendor; `MockServerDependencies`
//! supplies the server's in-memory database and stores, which these routes do
//! not touch beyond the audit log. The server, its auth middleware, the
//! exporters, their status files, the secret shield and the self-test are
//! real.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{AuditEventFilter, AuditEventStore, TenantContext};
use ah_otel::test_support::OtlpHttpReceiver;
use ah_otel::{
    Attribute, ContentPolicy, ExportPipeline, KnownValueScanner, SpanKind, SpanRecord,
    TelemetryEmitter, TelemetryShield,
};
use ah_rest_api_contract::{TelemetryOtelStatusResponse, TelemetryOtelTestExportResponse};
use ah_rest_server::error::ServerError;
use ah_rest_server::handlers::telemetry_otel::{get_otel_status, post_otel_test_export};
use ah_rest_server::middleware::tenant::AuthenticatedTenantPrincipal;
use ah_rest_server::state::AppState;
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use axum::Extension;
use axum::extract::State;
use reqwest::{Client, StatusCode};
use tokio::task::JoinHandle;

/// The credential the configured table references through `headers_env`:
/// the collector must receive it, no response may carry it.
const COLLECTOR_SECRET: &str = "otel-collector-credential-7f3a9c";
const SECRET_ENV: &str = "M5_TEST_OTEL_COLLECTOR_TOKEN";

async fn spawn_server(config: ServerConfig) -> (String, JoinHandle<()>, AppState) {
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let state_for_test = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server run");
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if client
            .get(format!("{base}/api/v1/healthz"))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (base, handle, state_for_test)
}

/// The `[telemetry.otel]` table of a collector at `endpoint`, its credential
/// header referenced from [`SECRET_ENV`].
fn table_for(endpoint: &str) -> serde_json::Value {
    serde_json::json!({
        "enabled": true,
        "preset": "custom",
        "endpoint": endpoint,
        "headers_env": { "x-m5-collector-token": SECRET_ENV },
        "scheduled_delay_ms": 50,
        "export_timeout_ms": 2000,
    })
}

/// The environment the server's routes read: its table, the status
/// directory and the credential variable.
fn telemetry_environment(
    table: Option<&serde_json::Value>,
    status_dir: &std::path::Path,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([
        (
            ah_otel::status::TELEMETRY_STATUS_DIR_ENV.to_string(),
            status_dir.to_string_lossy().into_owned(),
        ),
        (SECRET_ENV.to_string(), COLLECTOR_SECRET.to_string()),
    ]);
    if let Some(table) = table {
        env.insert(ah_otel::TELEMETRY_OTEL_ENV.to_string(), table.to_string());
    }
    env
}

fn env_lookup(env: &BTreeMap<String, String>) -> impl Fn(&str) -> Option<String> + '_ {
    move |name| env.get(name).cloned()
}

/// A real exporter reporting status as `component` into the environment's
/// status directory.
fn start_exporter(
    table: &serde_json::Value,
    component: &str,
    env: &BTreeMap<String, String>,
) -> Arc<ExportPipeline> {
    let table = serde_json::from_value(table.clone()).expect("a table");
    ah_otel::launch::start_pipeline(&table, component, &env_lookup(env))
        .expect("the exporter starts")
        .expect("enabled")
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}

#[tokio::test]
async fn otel_status_reports_the_exporters_real_counters_and_no_credentials() {
    let healthy = OtlpHttpReceiver::start().await;
    let refusing = OtlpHttpReceiver::start().await;
    refusing.fail_with(Some(axum::http::StatusCode::SERVICE_UNAVAILABLE));
    let status = tempfile::tempdir().unwrap();
    let table = table_for(healthy.endpoint());
    let env = telemetry_environment(Some(&table), status.path());

    // A recorder-like exporter: four spans, one carrying a session secret
    // twice, and a metric point.
    let exporting = start_exporter(&table, "ah-recorder", &env);
    let shield = TelemetryShield::ready(vec![Arc::new(
        KnownValueScanner::new([(
            "hunter2-session-secret".to_string(),
            "[AH_TKN_1]".to_string(),
        )])
        .unwrap(),
    )]);
    let emitter = TelemetryEmitter::new(Arc::clone(&exporting), shield, ContentPolicy::default());
    for index in 0..4 {
        let mut span = SpanRecord::root(format!("ah.turn {index}"), SpanKind::Internal);
        if index == 0 {
            span.set_attribute(
                "error.message",
                "hunter2-session-secret then hunter2-session-secret",
            );
        }
        emitter.emit(span);
    }
    emitter.record_metric(
        &ah_otel::semconv::LLM_COST_USD,
        0.25,
        vec![Attribute::new("gen_ai.system", "anthropic")],
    );
    assert!(exporting.flush(Duration::from_secs(20)).await, "flush");

    // A proxy-like exporter whose collector refuses everything.
    let mut refused_table = table.clone();
    refused_table["endpoint"] = serde_json::json!(refusing.endpoint());
    let dropping = start_exporter(&refused_table, "llm-api-proxy", &env);
    let dropping_emitter = TelemetryEmitter::new(
        Arc::clone(&dropping),
        TelemetryShield::without_session_secrets(),
        ContentPolicy::default(),
    );
    for index in 0..3 {
        dropping_emitter.emit(SpanRecord::root(format!("chat {index}"), SpanKind::Client));
    }
    dropping.flush(Duration::from_secs(20)).await;

    let (base, handle, _) = spawn_server(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        telemetry_environment: Some(env.clone()),
        ..Default::default()
    })
    .await;
    let client = Client::new();

    // The worker refreshes its file after each cycle; poll until the route
    // reports what the exporters counted.
    let exporting_stats = exporting.stats();
    let dropping_stats = dropping.stats();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let (document, body) = loop {
        let response = client
            .get(format!("{base}/api/v1/telemetry/otel/status"))
            .send()
            .await
            .expect("status request");
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.bytes().await.unwrap().to_vec();
        let document: TelemetryOtelStatusResponse = serde_json::from_slice(&body).unwrap();
        let recorder = document.processes.iter().find(|p| p.component == "ah-recorder");
        let proxy = document.processes.iter().find(|p| p.component == "llm-api-proxy");
        if recorder.is_some_and(|p| p.exported_spans == exporting_stats.exported_spans)
            && proxy.is_some_and(|p| p.dropped_items >= 3)
        {
            break (document, body);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the status never caught up: {document:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    let configured = document.configured.as_ref().expect("the server's table");
    assert!(configured.enabled);
    assert_eq!(configured.preset, "custom");
    assert_eq!(configured.protocol, "otlp-http");
    assert_eq!(configured.source, "configuration");
    assert_eq!(configured.error, None);

    let recorder = document.processes.iter().find(|p| p.component == "ah-recorder").unwrap();
    assert_eq!(recorder.state, "active");
    assert_eq!(recorder.exported_spans, 4);
    assert_eq!(recorder.exported_spans, exporting_stats.exported_spans);
    assert_eq!(
        recorder.exported_metric_points,
        exporting_stats.exported_metric_points
    );
    assert!(recorder.exported_metric_points >= 1);
    assert_eq!(recorder.redactions_applied, 2, "both occurrences replaced");
    assert_eq!(recorder.dropped_items, 0);
    assert_eq!(recorder.endpoint, healthy.endpoint().trim_end_matches('/'));

    let proxy = document.processes.iter().find(|p| p.component == "llm-api-proxy").unwrap();
    // The three refused spans, exactly; the refusing exporter keeps dropping
    // its own metric points (the drop counter) on every cycle, so the total
    // only has a floor.
    let refused_spans = proxy
        .dropped
        .iter()
        .find(|d| d.signal == "spans" && d.reason == "upstream_error")
        .map(|d| d.count);
    assert_eq!(refused_spans, Some(3), "{:?}", proxy.dropped);
    assert!(proxy.dropped_items >= 3);
    assert!(dropping_stats.dropped.values().sum::<u64>() >= 3);
    assert_eq!(
        proxy.dropped_items,
        proxy.dropped.iter().map(|d| d.count).sum::<u64>(),
        "the total is the sum of its series"
    );
    assert_eq!(proxy.exported_spans, 0);

    assert_eq!(document.totals.active_exporters, 2);
    assert_eq!(document.totals.exported_spans, 4);
    assert_eq!(document.totals.redactions_applied, 2);
    assert_eq!(
        document.totals.dropped_items,
        recorder.dropped_items + proxy.dropped_items
    );

    // The credential reached the collector, and nothing returns it.
    assert!(
        healthy.trace_request_headers().iter().any(|headers| headers
            .get("x-m5-collector-token")
            .is_some_and(|v| v == COLLECTOR_SECRET)),
        "the exporter sent its credential header"
    );
    assert!(
        !contains(&body, COLLECTOR_SECRET),
        "the status leaked a credential"
    );
    assert!(
        !contains(&body, "x-m5-collector-token"),
        "the status names a header"
    );
    assert!(!contains(&body, "hunter2-session-secret"));
    handle.abort();
}

#[tokio::test]
async fn otel_test_export_reaches_a_local_collector_and_replaces_the_canary() {
    let receiver = OtlpHttpReceiver::start().await;
    let status = tempfile::tempdir().unwrap();
    let table = table_for(receiver.endpoint());
    let (base, handle, _) = spawn_server(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        telemetry_environment: Some(telemetry_environment(Some(&table), status.path())),
        ..Default::default()
    })
    .await;
    let client = Client::new();
    let response = client
        .post(format!("{base}/api/v1/telemetry/otel/test-export"))
        .json(&serde_json::json!({ "timeoutSecs": 20 }))
        .send()
        .await
        .expect("test-export request");
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.bytes().await.unwrap().to_vec();
    let outcome: TelemetryOtelTestExportResponse = serde_json::from_slice(&body).unwrap();
    assert!(outcome.ok, "{outcome:?}");
    assert!(outcome.accepted && outcome.canary_replaced, "{outcome:?}");
    assert_eq!(outcome.exported_spans, outcome.expected_spans);
    assert_eq!(outcome.expected_spans, 3);
    assert_eq!(outcome.dropped_items, 0);
    assert!(outcome.canary_redactions >= 1);
    assert_eq!(outcome.error, None);
    assert_eq!(outcome.endpoint, receiver.endpoint().trim_end_matches('/'));

    // Vacuity guard: the synthetic trace reached the collector, with the
    // table's credential, and its prompt carries the replacement.
    let raw = receiver.raw_trace_bodies().concat();
    assert!(
        contains(&raw, "[REDACTED]"),
        "the prompt event was exported"
    );
    let names: Vec<String> = receiver.spans().into_iter().map(|s| s.name).collect();
    assert!(names.iter().any(|n| n == "ah.campaign"), "{names:?}");
    assert!(
        receiver.trace_request_headers().iter().any(|headers| headers
            .get("x-m5-collector-token")
            .is_some_and(|v| v == COLLECTOR_SECRET))
    );
    // Negative control: the canary appears nowhere it was sent, and the
    // response carries no canary and no credential.
    assert!(!contains(&raw, ah_otel::self_test::CANARY_PREFIX));
    assert!(!contains(&body, ah_otel::self_test::CANARY_PREFIX));
    assert!(!contains(&body, COLLECTOR_SECRET));

    // The run left its exporter's status behind, under its own component.
    let status_body = client
        .get(format!("{base}/api/v1/telemetry/otel/status"))
        .send()
        .await
        .unwrap()
        .json::<TelemetryOtelStatusResponse>()
        .await
        .unwrap();
    assert!(
        status_body.processes.iter().any(|p| p.component == "ah-server-test-export"),
        "{status_body:?}"
    );

    // A collector that refuses the export: the self-test ran, and failed.
    receiver.fail_with(Some(axum::http::StatusCode::SERVICE_UNAVAILABLE));
    let refused: TelemetryOtelTestExportResponse = client
        .post(format!("{base}/api/v1/telemetry/otel/test-export"))
        .json(&serde_json::json!({ "timeoutSecs": 20 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !refused.ok && !refused.accepted && refused.canary_replaced,
        "{refused:?}"
    );
    assert!(refused.error.is_some());

    // An out-of-range wait is refused before anything is sent.
    let response = client
        .post(format!("{base}/api/v1/telemetry/otel/test-export"))
        .json(&serde_json::json!({ "timeoutSecs": 600 }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    handle.abort();

    // No table configured: nothing to test.
    let (base, handle, _) = spawn_server(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        telemetry_environment: Some(telemetry_environment(None, status.path())),
        ..Default::default()
    })
    .await;
    let response = client
        .post(format!("{base}/api/v1/telemetry/otel/test-export"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let document: TelemetryOtelStatusResponse = client
        .get(format!("{base}/api/v1/telemetry/otel/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(document.configured.is_none());
    handle.abort();
}

#[tokio::test]
async fn otel_health_routes_refuse_callers_who_do_not_administer_the_host() {
    let receiver = OtlpHttpReceiver::start().await;
    let status = tempfile::tempdir().unwrap();
    let table = table_for(receiver.endpoint());
    let env = telemetry_environment(Some(&table), status.path());
    let client = Client::new();
    let routes = [
        (reqwest::Method::GET, "/api/v1/telemetry/otel/status"),
        (reqwest::Method::POST, "/api/v1/telemetry/otel/test-export"),
    ];

    // Single-user server with an API key: no key, no access.
    const OWNER_KEY: &str = "m5-telemetry-owner-key";
    let (base, handle, _) = spawn_server(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        api_key: Some(OWNER_KEY.to_string()),
        telemetry_environment: Some(env.clone()),
        ..Default::default()
    })
    .await;
    for (method, path) in &routes {
        let response =
            client.request(method.clone(), format!("{base}{path}")).send().await.unwrap();
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "{method} {path}"
        );
    }
    let response = client
        .get(format!("{base}/api/v1/telemetry/otel/status"))
        .header("Authorization", format!("ApiKey {OWNER_KEY}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the local owner is served"
    );
    handle.abort();

    // Multi-tenant server: an organization's own roles do not administer
    // the host; the platform administrator does.
    const JWT_SECRET: &str = "m5-telemetry-otel-test-signing-secret";
    let (base, handle, _) = spawn_server(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(JWT_SECRET.to_string()),
        telemetry_environment: Some(env.clone()),
        ..Default::default()
    })
    .await;
    let token = |subject: &str, role: &str| {
        jsonwebtoken::encode(
            &jsonwebtoken::Header::default(),
            &serde_json::json!({
                "sub": subject,
                "org_id": "123e4567-e89b-12d3-a456-426614174000",
                "roles": [role],
                "exp": (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp(),
            }),
            &jsonwebtoken::EncodingKey::from_secret(JWT_SECRET.as_bytes()),
        )
        .expect("sign fixture JWT")
    };
    for role in ["owner", "admin", "operator", "viewer"] {
        for (method, path) in &routes {
            let response = client
                .request(method.clone(), format!("{base}{path}"))
                .bearer_auth(token("org-member", role))
                .send()
                .await
                .unwrap();
            let status_code = response.status();
            let body = response.text().await.unwrap();
            assert_eq!(
                status_code,
                StatusCode::FORBIDDEN,
                "{role}: {method} {path}"
            );
            assert!(
                !body.contains(receiver.endpoint()),
                "{role} learned the endpoint"
            );
        }
    }
    assert!(
        receiver.raw_trace_bodies().is_empty(),
        "a refused self-test sent nothing"
    );
    let response = client
        .get(format!("{base}/api/v1/telemetry/otel/status"))
        .bearer_auth(token("platform-operator", "platform_admin"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the platform administrator is served"
    );
    handle.abort();

    // The handler's own gate, for a principal the single-user middleware
    // never produces: a viewer is refused, and the refusal is audit-logged.
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        telemetry_environment: Some(env),
        ..Default::default()
    };
    let state = MockServerDependencies::new(config).await.expect("mock deps").into_state();
    let tenant = TenantContext::default();
    let viewer = AuthenticatedTenantPrincipal {
        user_id: Some("viewer-user".into()),
        role: Some("viewer".into()),
    };
    let denied = get_otel_status(
        Extension(tenant.clone()),
        Extension(viewer.clone()),
        State(state.clone()),
    )
    .await;
    assert!(matches!(denied, Err(ServerError::Forbidden(_))));
    let denied = post_otel_test_export(
        Extension(tenant.clone()),
        Extension(viewer),
        State(state.clone()),
        None,
    )
    .await;
    assert!(matches!(denied, Err(ServerError::Forbidden(_))));
    let audit = AuditEventStore::new(state.db.pool(), &tenant);
    let denials = audit
        .list(&AuditEventFilter {
            path_prefix: Some("/api/v1/telemetry/otel/".to_string()),
            denied_only: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        denials.len(),
        2,
        "both refusals are audit-logged: {denials:?}"
    );
    assert!(receiver.raw_trace_bodies().is_empty());
}
