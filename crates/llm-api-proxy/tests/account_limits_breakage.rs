// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The proxy's breakage reports over the daemon's outbox route (milestone
//! AL22 of `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § Collector health, "Breakage
//! telemetry", the `proxy_header` and `proxy_body` rows).
//!
//! The real limit recorder (`AccountLimitRecorder`, writing to a real daemon
//! database) reports through the real `DaemonOutboxReporter` and its HTTP
//! client to the real daemon router (`ah_rest_server::Server` over
//! `DefaultServerDependencies`, its data-auth layer and the BI5b outbox
//! route), whose `OutboxService` is the client runtime's real outbox and
//! consent gate. The GUI token is minted from the server's own `UiAuth`
//! store, as the control socket mints it for the launcher.
//!
//! # Mocks
//!
//! None. No ingest service is involved: these tests stop at the daemon's
//! outbox (its preview is the exact bytes the sender would post); the
//! sender and the ingest fixture are exercised in
//! `crates/ah-rest-server/tests/account_limits_breakage.rs`. The gate is the
//! real `ConsentGate` over a `[breakage-reports]` layer built in the test
//! (dry-run, which needs no consent receipt: reporting is on, nothing leaves
//! the host).
//!
//! Every value is invented; the drifted body and headers carry seeded
//! markers that no event may hold.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_account_limits::UsageEndpoint;
use ah_breakage_report::client::{
    ConsentGate, GateSource, InstallationStore, KillSwitches, Outbox, OutboxService, Timer,
};
use ah_breakage_report::{Component, OsFamily, ReportingClient, validate_report_at};
use ah_config_types::breakage_reports::BreakageReportsLayer;
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use ah_domain_types::AgentSoftware;
use ah_rest_server::{
    Server, ServerConfig, data_auth::UiCredentialKind, dependencies::DefaultServerDependencies,
};
use llm_api_proxy::account_limits::{AccountLimitRecorder, DaemonDatabaseSink};
use llm_api_proxy::breakage_outbox::{BreakageSubmitter, DaemonOutboxHttp, DaemonOutboxReporter};
use serde_json::{Value, json};

const MARKERS: &[&str] = &[
    "drift.marker@example.invalid",
    "Acme Marker Org",
    "al22-marker-account",
    "73.456789",
    "2031-07-19T11:22:33Z",
];

/// The outbox's clock, set by the test.
#[derive(Debug)]
struct TestTimer(AtomicI64);

impl Timer for TestTimer {
    fn now_unix(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    fn sleep(
        &self,
        seconds: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        self.0.fetch_add(i64::try_from(seconds).unwrap_or(0), Ordering::SeqCst);
        Box::pin(async {})
    }
}

#[derive(Clone, Default)]
struct CapturedLog(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl CapturedLog {
    fn global() -> Self {
        static LOG: std::sync::OnceLock<CapturedLog> = std::sync::OnceLock::new();
        LOG.get_or_init(|| {
            let log = CapturedLog::default();
            let writer = log.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish();
            let _ = tracing::subscriber::set_global_default(subscriber);
            log
        })
        .clone()
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("log")).into_owned()
    }
}

/// The daemon's router serving an outbox whose gate is `section`.
struct Daemon {
    base: String,
    service: Arc<OutboxService>,
    timer: Arc<TestTimer>,
    ui_auth: Arc<ah_rest_server::data_auth::UiAuth>,
    dir: tempfile::TempDir,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Daemon {
    async fn start(section: Value) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        // An hour boundary plus ten minutes (2031-07-18T10:10:00Z).
        let timer = Arc::new(TestTimer(AtomicI64::new(1_942_135_200 + 600)));
        let layer = BreakageReportsLayer::from_layer_document(
            ScopeRef::new("user", ConfigScopeTier::Configured),
            &json!({ "breakage-reports": section }),
        )
        .expect("a valid section")
        .expect("a section");
        let gate_source: GateSource = Arc::new(move || {
            ConsentGate::new(
                std::slice::from_ref(&layer),
                &BTreeSet::new(),
                KillSwitches::NONE,
            )
        });
        let service = Arc::new(OutboxService::new(
            Outbox::new(
                ReportingClient::new("0.7.3", Component::Daemon, OsFamily::Linux)
                    .expect("a release"),
                timer.clone(),
            ),
            InstallationStore::new(dir.path().join("state")),
            gate_source,
        ));
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: dir.path().join("rest.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(dir.path().join("recordings")),
            breakage_reports: Some(Arc::clone(&service)),
            ..ServerConfig::default()
        };
        let deps = DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("dependencies");
        let (state, _abort_handles) = deps.into_state_with_abort_handles();
        let ui_auth = Arc::clone(&state.ui_auth);
        let server = Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base = format!("http://{}", bound.local_addr());
        let task = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let http = reqwest::Client::builder().no_proxy().build().expect("client");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(response) = http.get(format!("{base}/api/v1/healthz")).send().await {
                if response.status().is_success() {
                    break;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the daemon did not become healthy"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Self {
            base,
            service,
            timer,
            ui_auth,
            dir,
            task,
        }
    }

    /// The reporter a capture wrapper on the host gets: the daemon's URL and
    /// a GUI token, as the launcher hands them over.
    fn reporter(&self) -> Arc<DaemonOutboxReporter> {
        let token = self.ui_auth.mint(UiCredentialKind::GuiToken).expect("a GUI token");
        DaemonOutboxReporter::spawn(Arc::new(
            DaemonOutboxHttp::new(&self.base, token).expect("a loopback client"),
        ))
        .expect("a runtime")
    }

    fn recorder(&self, reporter: Arc<DaemonOutboxReporter>) -> AccountLimitRecorder {
        AccountLimitRecorder::new(
            Arc::new(DaemonDatabaseSink::new(
                self.dir.path().join("daemon.sqlite"),
                ah_local_db::DEFAULT_TENANT_ID.to_string(),
            )),
            AgentSoftware::Claude,
            "dev-al22-proxy".to_string(),
        )
        .with_breakage(reporter)
    }

    fn open_keys(&self) -> usize {
        self.service.outbox().lock().expect("outbox").open_keys()
    }

    fn reports_after_the_hour(&self) -> Vec<Value> {
        self.timer.0.fetch_add(3_600, Ordering::SeqCst);
        let now = self.timer.now_unix();
        self.service
            .preview()
            .reports
            .iter()
            .map(|bytes| {
                validate_report_at(bytes, now).expect("the real validator accepts the report");
                serde_json::from_slice(bytes).expect("JSON")
            })
            .collect()
    }
}

/// A usage body of Claude Code's `/api/oauth/usage` whose share is a string,
/// holding every marker.
fn drifted_body() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "five_hour": {"utilization": "73.456789", "resets_at": "2031-07-19T11:22:33Z"},
        "seven_day": {"utilization": 12.0, "resets_at": "2031-07-19T11:22:33Z"},
        "acme_marker_member": {
            "email": "drift.marker@example.invalid",
            "organization": "Acme Marker Org",
            "account": "al22-marker-account"
        }
    }))
    .expect("serialize")
}

/// Response headers with a 5-hour utilization of 7 (700 %) and a weekly
/// reset that is not a number, beside a label and a status the table
/// ignores.
fn drifted_headers() -> Vec<(&'static str, &'static str)> {
    vec![
        ("anthropic-ratelimit-unified-5h-utilization", "7"),
        ("anthropic-ratelimit-unified-5h-reset", "1942138800"),
        ("anthropic-ratelimit-unified-7d-utilization", "0.25"),
        ("anthropic-ratelimit-unified-7d-reset", "Acme Marker Org"),
        (
            "anthropic-ratelimit-unified-slow-budget-utilization",
            "73.456789",
        ),
        (
            "anthropic-ratelimit-unified-slow-status",
            "al22-marker-account",
        ),
        ("x-organization-email", "drift.marker@example.invalid"),
    ]
}

/// Wait until `reporter` has posted `count` events.
async fn posted(reporter: &DaemonOutboxReporter, count: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while reporter.posted() < count {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} of {count} events posted",
            reporter.posted()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_al22_proxy_drift_submits_one_validated_event_per_kind() {
    let log = CapturedLog::global();
    let daemon = Daemon::start(json!({"enabled": true, "dry-run": true})).await;
    let reporter = daemon.reporter();
    let recorder = daemon.recorder(reporter.clone());
    assert!(recorder.reports_breakage());

    // One drifted usage body (`proxy_body`) and one response with two
    // rejected header values (`proxy_header`).
    recorder.record_usage_body(
        "work-a",
        UsageEndpoint::AnthropicOauthUsage,
        None,
        &drifted_body(),
    );
    recorder.record_response("work-a", None, drifted_headers());
    posted(&reporter, 3).await;
    assert_eq!(daemon.open_keys(), 3);

    // Rate-limited and deduplicated: the same drift on every response of an
    // hour hands the daemon ten events, which the outbox counts under one
    // key, so its report says 10.
    for _ in 0..40 {
        recorder.record_usage_body(
            "work-a",
            UsageEndpoint::AnthropicOauthUsage,
            None,
            &drifted_body(),
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    posted(&reporter, 12).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        reporter.posted(),
        12,
        "ten of one event per hour from a process"
    );
    assert_eq!(reporter.dropped(), 31);
    assert_eq!(daemon.open_keys(), 3);

    let reports = daemon.reports_after_the_hour();
    assert_eq!(reports.len(), 3, "{reports:#?}");
    let mut by_path: Vec<(String, Value)> = reports
        .iter()
        .map(|report| {
            (
                report["changed_fields"][0]["path"].as_str().expect("a path").to_string(),
                report.clone(),
            )
        })
        .collect();
    by_path.sort_by(|a, b| a.0.cmp(&b.0));
    let paths: Vec<&str> = by_path.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "anthropic-ratelimit-unified-5h-utilization",
            "anthropic-ratelimit-unified-7d-reset",
            "five_hour.utilization",
        ]
    );
    let (_, utilization) = &by_path[0];
    assert_eq!(utilization["collection_path"], "proxy_header");
    assert_eq!(
        utilization["surface"],
        "anthropic.ratelimit_unified_headers"
    );
    assert_eq!(utilization["error_class"], "value_out_of_range");
    assert_eq!(utilization["variant"], "unknown");
    assert_eq!(utilization["occurrences"], 1);
    let (_, reset) = &by_path[1];
    assert_eq!(reset["error_class"], "type_mismatch");
    let (_, body) = &by_path[2];
    assert_eq!(body["collection_path"], "proxy_body");
    assert_eq!(body["surface"], "anthropic.oauth_usage");
    assert_eq!(body["provider"], "anthropic");
    assert_eq!(body["variant"], "v1");
    assert_eq!(body["error_class"], "type_mismatch");
    assert_eq!(body["occurrences"], 10, "ten events counted under one key");

    // No marker in a report or in the captured log of the whole run (the
    // proxy's and the daemon's, in this process).
    let captured = log.text();
    let mut hits = 0;
    for text in reports.iter().map(Value::to_string).chain(std::iter::once(captured.clone())) {
        for marker in MARKERS {
            hits += text.matches(marker).count();
        }
    }
    let _ = writeln!(
        std::io::stderr(),
        "privacy scan: {} reports, {} bytes of captured log, {hits} occurrence(s) of {} markers",
        reports.len(),
        captured.len(),
        MARKERS.len()
    );
    assert!(!captured.is_empty(), "the log capture is live");
    assert_eq!(hits, 0, "a seeded marker left the parsers");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_al22_proxy_with_reporting_off_builds_and_posts_nothing() {
    let daemon = Daemon::start(json!({"enabled": false})).await;
    let reporter = daemon.reporter();
    // The reporter asks the daemon at once; the gate is off.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while reporter.enabled() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the reporter never saw the gate"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let recorder = daemon.recorder(reporter.clone());
    recorder.record_usage_body(
        "work-a",
        UsageEndpoint::AnthropicOauthUsage,
        None,
        &drifted_body(),
    );
    recorder.record_response("work-a", None, drifted_headers());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(reporter.posted(), 0, "nothing was posted");
    assert_eq!(reporter.dropped(), 0, "no event was even built");
    assert_eq!(daemon.open_keys(), 0);
    assert!(daemon.reports_after_the_hour().is_empty());
}

/// Milestone AL26 (closes AL22's deviation 4; spec § Collector health,
/// "Breakage telemetry", "How it is wired"): a prepared session of the
/// long-running proxy whose `/prepare-session` binding carries the daemon's
/// outbox coordinates reports its recorder's drift over the outbox route,
/// exactly as a capture wrapper on the host does: two rejected header values
/// reach the daemon's outbox as two validated `proxy_header` reports, with
/// no marker. The coordinates' token never appears in the binding's `Debug`.
/// Negative control: a session prepared without the coordinates (the gate
/// was off, so the launcher sent none) records but reports nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_al26_a_prepared_session_reports_breakage_over_the_outbox_route() {
    use llm_api_proxy::breakage_outbox::BreakageOutboxCoordinates;
    use llm_api_proxy::proxy::{ExtendedProviderDefinition, ProviderDefinition};
    use llm_api_proxy::rate_limit_wait::{RateLimitWaitSettings, SessionAccountBinding};
    use llm_api_proxy::{LlmApiProxy, ProxyConfig};

    let daemon = Daemon::start(json!({"enabled": true, "dry-run": true})).await;
    let proxy = LlmApiProxy::new(ProxyConfig::default()).await.expect("proxy");
    let token = daemon.ui_auth.mint(UiCredentialKind::GuiToken).expect("a GUI token");
    for (api_key, coordinates) in [
        (
            "sk-session-al26-reporting",
            Some(BreakageOutboxCoordinates {
                base_url: daemon.base.clone(),
                token: token.clone(),
            }),
        ),
        ("sk-session-al26-silent", None),
    ] {
        proxy
            .prepare_session_extended(
                api_key.to_string(),
                vec![ExtendedProviderDefinition {
                    provider: ProviderDefinition {
                        name: "anthropic".into(),
                        base_url: "http://127.0.0.1:9".into(),
                        headers: std::collections::HashMap::new(),
                        auth_mode: Default::default(),
                        cloaking: false,
                        browser_backend: None,
                    },
                    alternate_credentials: vec![],
                    dynamic_credential_source: None,
                }],
                vec![],
                "anthropic".into(),
                false,
            )
            .await
            .expect("prepare the session");
        let binding = SessionAccountBinding {
            database: Some(daemon.dir.path().join("daemon.sqlite")),
            associated_account: Some("work-a".to_string()),
            provider: Some("anthropic".to_string()),
            device_id: Some("dev-al26-proxy".to_string()),
            breakage_outbox: coordinates,
            ..SessionAccountBinding::default()
        };
        assert!(
            !format!("{binding:?}").contains(&token),
            "the binding's Debug never prints the token"
        );
        proxy
            .configure_session_rate_limits(
                api_key,
                &RateLimitWaitSettings {
                    wait_out_session_limit_up_to_secs: Some(15 * 60),
                    agent: Some(AgentSoftware::Claude),
                },
                Some(binding),
            )
            .await
            .expect("configure the session");
    }

    // The silent session records (it has a recorder) but reports nothing.
    let silent = proxy
        .session_limit_recorder("sk-session-al26-silent")
        .await
        .expect("a recorder");
    assert!(!silent.reports_breakage());
    silent.record_response("work-a", None, drifted_headers());

    let recorder = proxy
        .session_limit_recorder("sk-session-al26-reporting")
        .await
        .expect("a recorder");
    assert!(recorder.reports_breakage(), "the session reports breakage");
    recorder.record_response("work-a", None, drifted_headers());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while daemon.open_keys() < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} of 2 events reached the outbox",
            daemon.open_keys()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(daemon.open_keys(), 2, "the silent session added none");
    let reports = daemon.reports_after_the_hour();
    assert_eq!(reports.len(), 2, "{reports:#?}");
    for report in &reports {
        assert_eq!(report["collection_path"], "proxy_header");
        assert_eq!(report["surface"], "anthropic.ratelimit_unified_headers");
        let text = report.to_string();
        for marker in MARKERS {
            assert!(!text.contains(marker), "{marker} in {text}");
        }
    }
}

/// Milestone AL26, the token's lifetime (the review's security finding): a
/// prepared session's reporter holds the launch's connection-bound GUI token,
/// which the daemon revokes when the launch's control connection closes
/// (`ah_server::rpc::server` tests `a_connection_bound_token_dies_with_its_
/// connection`). Once revoked, the session's drift reaches nothing: the
/// daemon refuses the token and the reporter stops. Revocation is the real
/// `UiAuth::revoke` the connection loop calls. Control: a session prepared
/// with a token that is still live reports the same drift, so the daemon and
/// its outbox accept events in this very test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_al26_a_prepared_session_reports_nothing_once_the_launch_token_is_revoked() {
    use ah_rest_server::data_auth::UiSecretId;
    use llm_api_proxy::breakage_outbox::BreakageOutboxCoordinates;
    use llm_api_proxy::proxy::{ExtendedProviderDefinition, ProviderDefinition};
    use llm_api_proxy::rate_limit_wait::{RateLimitWaitSettings, SessionAccountBinding};
    use llm_api_proxy::{LlmApiProxy, ProxyConfig};

    let daemon = Daemon::start(json!({"enabled": true, "dry-run": true})).await;
    let proxy = LlmApiProxy::new(ProxyConfig::default()).await.expect("proxy");
    let revoked = daemon.ui_auth.mint(UiCredentialKind::GuiToken).expect("a GUI token");
    let live = daemon.ui_auth.mint(UiCredentialKind::GuiToken).expect("a GUI token");
    for (api_key, token) in [
        ("sk-session-al26-ended-launch", &revoked),
        ("sk-session-al26-live-launch", &live),
    ] {
        proxy
            .prepare_session_extended(
                api_key.to_string(),
                vec![ExtendedProviderDefinition {
                    provider: ProviderDefinition {
                        name: "anthropic".into(),
                        base_url: "http://127.0.0.1:9".into(),
                        headers: std::collections::HashMap::new(),
                        auth_mode: Default::default(),
                        cloaking: false,
                        browser_backend: None,
                    },
                    alternate_credentials: vec![],
                    dynamic_credential_source: None,
                }],
                vec![],
                "anthropic".into(),
                false,
            )
            .await
            .expect("prepare the session");
        proxy
            .configure_session_rate_limits(
                api_key,
                &RateLimitWaitSettings {
                    wait_out_session_limit_up_to_secs: Some(15 * 60),
                    agent: Some(AgentSoftware::Claude),
                },
                Some(SessionAccountBinding {
                    database: Some(daemon.dir.path().join("daemon.sqlite")),
                    associated_account: Some("work-a".to_string()),
                    provider: Some("anthropic".to_string()),
                    device_id: Some("dev-al26-proxy".to_string()),
                    breakage_outbox: Some(BreakageOutboxCoordinates {
                        base_url: daemon.base.clone(),
                        token: token.clone(),
                    }),
                    ..SessionAccountBinding::default()
                }),
            )
            .await
            .expect("configure the session");
    }

    // The launch ended: the daemon revokes its token, as the control
    // connection's loop does when the connection closes.
    assert_eq!(
        daemon.ui_auth.revoke(&UiSecretId::of(&revoked)).expect("revoke"),
        1,
        "the live launch's token stays outstanding"
    );
    let ended = proxy
        .session_limit_recorder("sk-session-al26-ended-launch")
        .await
        .expect("a recorder");
    ended.record_response("work-a", None, drifted_headers());
    // Long enough for the poster to ask the daemon, post and be refused.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(daemon.open_keys(), 0, "a revoked token posts nothing");

    let live_recorder = proxy
        .session_limit_recorder("sk-session-al26-live-launch")
        .await
        .expect("a recorder");
    live_recorder.record_response("work-a", None, drifted_headers());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while daemon.open_keys() < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} of 2 events of the live launch reached the outbox",
            daemon.open_keys()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// AL27: a usage body whose limit-reset member has an unknown shape
/// (`juniper_tide` without `eligible`) records its windows and reports one
/// `proxy_body` drift of that member alone: the body's surface, variant `v1`,
/// the member's path, and no seeded marker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_al27_a_reshaped_reset_member_reports_its_own_drift_and_keeps_the_windows() {
    let daemon = Daemon::start(json!({"enabled": true, "dry-run": true})).await;
    let reporter = daemon.reporter();
    let recorder = daemon.recorder(reporter.clone());
    let body = serde_json::to_vec(&json!({
        "five_hour": {"utilization": 31.0, "resets_at": "2031-07-19T11:22:33Z"},
        "seven_day": {"utilization": 12.0, "resets_at": "2031-07-21T11:22:33Z"},
        "juniper_tide": {"available": true, "arm": "Acme Marker Org"}
    }))
    .expect("serialize");
    let observations = recorder
        .usage_body_observations("work-a", UsageEndpoint::AnthropicOauthUsage, &body, 0)
        .expect("the limits still read");
    assert_eq!(
        observations.len(),
        3,
        "the two windows and the 5-hour-limit marker (AL48), no banked-reset row"
    );
    recorder.record_usage_body("work-a", UsageEndpoint::AnthropicOauthUsage, None, &body);
    posted(&reporter, 1).await;
    let reports = daemon.reports_after_the_hour();
    assert_eq!(reports.len(), 1, "{reports:#?}");
    let report = &reports[0];
    assert_eq!(report["collection_path"], "proxy_body");
    assert_eq!(report["surface"], "anthropic.oauth_usage");
    assert_eq!(report["variant"], "v1");
    assert_eq!(report["error_class"], "missing_field");
    assert_eq!(report["changed_fields"][0]["path"], "juniper_tide.eligible");
    assert!(!report.to_string().contains("Acme Marker"), "{report}");
}
