// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device daemon's breakage-report outbox routes
//! (`specs/Breakage-Ingestion-API.md` § Architecture), milestone BI5b.
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies` and a
//! real SQLite database, the daemon's own router and its data-auth layer) is
//! served on loopback TCP and driven with plain HTTP requests. Its outbox is
//! the client runtime's real `OutboxService`, whose consent gate is resolved
//! by the real `config-core` loader from real configuration files in a
//! temporary directory, over a real state directory. UI credentials are
//! minted from the server's own `UiAuth` store and session capability tokens
//! from its own issuer (the stores the control socket mints into; the control
//! socket's peer checks are tested in `crates/ah-cli/tests/daemon_rest.rs`).
//!
//! # Mocks
//!
//! - The ingest service is the loopback fixture server of BI5
//!   (`crates/ah-breakage-report/tests/client_common/mod.rs`, included here by
//!   path), because `agent-harbor` crates may not depend on the `platform`
//!   service (spec § Placement). It applies the real shared validator to
//!   every body it receives; its justification is in that file's header, and
//!   the real-service leg is BI7. Only the preview test uses it.
//! - Time is the fixture's manual timer, injected into the outbox and the
//!   sender, so a test crosses an hour boundary without waiting for it (spec
//!   § Tests and fixtures, "Time"), and randomness a seeded generator.
//!
//! Every value is invented: version `0.7.3`, the registry's own ids, a
//! synthetic secret assembled at run time, tokens from a seeded generator.

#[path = "../../ah-breakage-report/tests/client_common/mod.rs"]
mod client_common;

use std::collections::BTreeSet;
use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_breakage_report::client::{
    ConsentGate, ConsentReceipt, GateSource, HttpTransport, InstallationRecord, InstallationStore,
    InstallationToken, KillSwitches, Outbox, OutboxService, Sender, Timer as _,
};
use ah_config_types::breakage_reports::BreakageReportsLayer;
use ah_config_types::policy_floor::ScopeRef;
use ah_rest_server::{
    Server, ServerConfig,
    data_auth::{UiAuth, UiCredentialKind},
    dependencies::DefaultServerDependencies,
    sdk_auth::SdkTokenIssuer,
};
use client_common::{
    Fixture, ManualTimer, SeededRandom, event, fake_token, hour, reporting_client,
};
use reqwest::StatusCode;
use serde_json::Value;
use tokio::task::JoinHandle;

const OUTBOX: &str = "/api/v1/breakage-reports/outbox";
const PREVIEW: &str = "/api/v1/breakage-reports/preview";

/// Everything the server under test wrote to its log, so a test can scan it
/// for the seeded markers.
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
    /// The process-wide log capture, installed once.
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
            // Another test binary harness may have installed one already;
            // then the scan below covers nothing, which `assert_captures`
            // detects.
            let _ = tracing::subscriber::set_global_default(subscriber);
            log
        })
        .clone()
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("log")).into_owned()
    }
}

/// The `[breakage-reports]` gate over real configuration files, through the
/// real loader, as the daemon builds it.
fn gate_source(config_dir: &std::path::Path, user_toml: &str) -> GateSource {
    std::fs::write(config_dir.join("user.toml"), user_toml).expect("user config");
    let config_dir = config_dir.to_path_buf();
    Arc::new(move || {
        let paths = config_core::paths::Paths {
            system: config_dir.join("system.toml"),
            user: config_dir.join("user.toml"),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        let Ok(resolved) = config_core::load_all_with_policy(
            &paths,
            None,
            &[],
            config_core::FileLayerPolicy::RejectInvalid,
        ) else {
            return OutboxService::closed_gate();
        };
        let layers: Vec<BreakageReportsLayer> = resolved
            .layers
            .iter()
            .filter_map(|layer| {
                BreakageReportsLayer::from_layer_document(
                    ScopeRef::new(layer.scope.policy_tag(), layer.tier),
                    &layer.json,
                )
                .ok()
                .flatten()
            })
            .collect();
        let enforced: BTreeSet<String> = resolved.provenance.enforced.clone();
        ConsentGate::new(&layers, &enforced, KillSwitches::NONE)
    })
}

struct RunningServer {
    base: String,
    ui_auth: Arc<UiAuth>,
    sdk_tokens: Arc<SdkTokenIssuer>,
    service: Arc<OutboxService>,
    handle: JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl RunningServer {
    fn gui_token(&self) -> String {
        self.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint a GUI token")
    }

    /// A WebUI session cookie's secret, through the one-time login exchange
    /// `ah webui --open` uses.
    async fn webui_cookie(&self) -> String {
        let code = self.ui_auth.mint(UiCredentialKind::LoginCode).expect("mint a login code");
        let secret = self
            .ui_auth
            .exchange_login_code(&code)
            .await
            .expect("exchange")
            .expect("a live code")
            .0;
        format!("{}={secret}", ah_rest_server::data_auth::UI_SESSION_COOKIE)
    }

    fn session_token(&self) -> String {
        self.sdk_tokens
            .mint_session_capability_token("session-bi5b-fixture", &[])
            .expect("mint a session token")
    }

    async fn post(&self, authorization: Option<String>, body: Vec<u8>) -> (StatusCode, String) {
        let mut request = client()
            .post(format!("{}{OUTBOX}", self.base))
            .header("content-type", "application/json")
            .body(body);
        if let Some(authorization) = authorization {
            request = request.header("authorization", authorization);
        }
        let response = request.send().await.expect("request");
        let status = response.status();
        (status, response.text().await.expect("body"))
    }

    async fn preview(&self) -> Value {
        let response = client()
            .get(format!("{}{PREVIEW}", self.base))
            .header("authorization", format!("AhUiToken {}", self.gui_token()))
            .send()
            .await
            .expect("preview");
        assert_eq!(response.status(), StatusCode::OK, "preview status");
        response.json().await.expect("preview json")
    }

    fn open_keys(&self) -> usize {
        self.service.outbox().lock().expect("outbox").open_keys()
    }
}

async fn start_server(timer: Arc<ManualTimer>, user_toml: &str) -> RunningServer {
    let temp = tempfile::tempdir().expect("tempdir");
    let config_dir = temp.path().join("config");
    std::fs::create_dir_all(&config_dir).expect("config dir");
    let store = InstallationStore::new(temp.path().join("state"));
    let service = Arc::new(OutboxService::new(
        Outbox::new(reporting_client(), timer),
        store,
        gate_source(&config_dir, user_toml),
    ));
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        breakage_reports: Some(Arc::clone(&service)),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let ui_auth = Arc::clone(&state.ui_auth);
    let sdk_tokens = Arc::clone(&state.sdk_tokens);
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let http = client();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = http.get(format!("{base}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    RunningServer {
        base,
        ui_auth,
        sdk_tokens,
        service,
        handle,
        _temp: temp,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .expect("client")
}

/// A synthetic Anthropic-shaped key (`sk-ant-api03-` and 32 characters),
/// assembled at run time from a seeded generator; returns the key and its
/// random part, the marker scanned for.
fn synthetic_key() -> (String, String) {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut random = SeededRandom::new(0xb15b_2026_1024);
    let filler: String = (0..32)
        .map(|_| char::from(ALPHABET[(random.next_u64() % ALPHABET.len() as u64) as usize]))
        .collect();
    (["sk-", "ant-", "api03-", &filler].concat(), filler)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_bi5b_daemon_outbox_route_validates_events() {
    let log = CapturedLog::global();
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z") + 600);
    // Reporting is not enabled: the outbox accepts events whatever the gate
    // says (so `preview` works); only the sender consults it.
    let server = start_server(Arc::clone(&timer), "").await;
    let valid = event(0).to_json_bytes().expect("wire form");

    // A GUI token: accepted into the outbox.
    let (status, body) = server
        .post(
            Some(format!("AhUiToken {}", server.gui_token())),
            valid.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "GUI token: {body}");
    let answer: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(answer["outcome"], "new_key");
    assert_eq!(server.open_keys(), 1);
    // The same event again counts under the same key.
    let (status, body) = server
        .post(
            Some(format!("AhUiToken {}", server.gui_token())),
            valid.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).expect("json")["outcome"],
        "counted"
    );

    // A secret-shaped field path: 422, nothing counted, nothing echoed.
    let (key, marker) = synthetic_key();
    let text = String::from_utf8(event(1).to_json_bytes().expect("wire")).expect("utf-8");
    let secret_event = text.replacen("used_daily", &key, 1);
    assert!(
        secret_event.contains(&marker),
        "the fixture holds the marker"
    );
    let (status, body) = server
        .post(
            Some(format!("AhUiToken {}", server.gui_token())),
            secret_event.clone().into_bytes(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "secret-shaped path: {body}"
    );
    assert!(body.contains("secret_detected"), "names the reason: {body}");
    assert!(
        !body.contains(&marker),
        "the refusal must not echo the value"
    );
    assert_eq!(
        server.open_keys(),
        1,
        "a refused event leaves no outbox entry"
    );

    // Other refusals of the validator: an unregistered tuple, a report's
    // envelope, a body that is not JSON.
    let unregistered = text.replace("anthropic.oauth_usage", "anthropic.not_registered");
    let (status, _) = server
        .post(
            Some(format!("AhUiToken {}", server.gui_token())),
            unregistered.into_bytes(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "unregistered surface"
    );
    let (status, _) = server
        .post(
            Some(format!("AhUiToken {}", server.gui_token())),
            b"not json".to_vec(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "not JSON");
    assert_eq!(server.open_keys(), 1);

    // A session capability token, as an agent holds: 403, even for a valid
    // event.
    let (status, body) = server
        .post(
            Some(format!("AhSessionToken {}", server.session_token())),
            valid.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "session token: {body}");
    // No credential, an unknown scheme, a forged GUI token: 401.
    let (status, _) = server.post(None, valid.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "unauthenticated");
    let (status, _) = server.post(Some("Basic Zm9vOmJhcg".to_string()), valid.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "unknown scheme");
    let (status, _) = server
        .post(
            Some("AhUiToken not-a-live-token".to_string()),
            valid.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "forged GUI token");
    // Without REST authentication configured, a Bearer cannot be validated.
    let (status, _) = server
        .post(
            Some("Bearer invented-rest-token".to_string()),
            valid.clone(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "unvalidated REST credential"
    );
    // The WebUI cookie never fills the outbox (a cross-site form could carry
    // it), not even on a request the browser marks same-origin; it may read
    // the preview.
    for fetch_site in [None, Some("same-origin")] {
        let mut request = client()
            .post(format!("{}{OUTBOX}", server.base))
            .header("content-type", "application/json")
            .header("cookie", server.webui_cookie().await)
            .body(valid.clone());
        if let Some(fetch_site) = fetch_site {
            request = request.header("sec-fetch-site", fetch_site);
        }
        let response = request.send().await.expect("cookie post");
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "WebUI cookie on POST ({fetch_site:?})"
        );
    }
    let response = client()
        .get(format!("{}{PREVIEW}", server.base))
        .header("cookie", server.webui_cookie().await)
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("cookie preview");
    assert_eq!(response.status(), StatusCode::OK, "WebUI cookie on GET");
    assert_eq!(
        server.open_keys(),
        1,
        "no refused request reached the outbox"
    );

    // The preview is refused without a credential, and with a session token.
    let response = client().get(format!("{}{PREVIEW}", server.base)).send().await.expect("preview");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = client()
        .get(format!("{}{PREVIEW}", server.base))
        .header(
            "authorization",
            format!("AhSessionToken {}", server.session_token()),
        )
        .send()
        .await
        .expect("preview");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let preview = server.preview().await;
    assert_eq!(preview["mode"], "off");
    assert_eq!(preview["off_reason"], "not_enabled");
    assert_eq!(preview["open_keys"], 1);
    assert_eq!(
        preview["reports"].as_array().map(Vec::len),
        Some(0),
        "the hour is open"
    );

    // The log never held the refused value.
    let captured = log.text();
    let hits = captured.matches(marker.as_str()).count();
    let mut report = std::io::stderr();
    let _ = writeln!(
        report,
        "privacy scan: {} bytes of captured server log, {hits} occurrence(s) of the seeded marker",
        captured.len()
    );
    assert!(
        captured.contains("breakage_reports_route_refused")
            || captured.contains("refused a breakage event"),
        "the capture is live (positive control)"
    );
    assert_eq!(hits, 0, "the seeded marker reached the server log");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_bi5b_preview_bytes_equal_sent_bytes() {
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z") + 600);
    let fixture = Fixture::start(Arc::clone(&timer)).await;
    let server = start_server(
        Arc::clone(&timer),
        &format!(
            "[breakage-reports]\nenabled = true\nendpoint = \"{}\"\n",
            fixture.endpoint()
        ),
    )
    .await;
    // The installation `ah breakage-reports enable` would have written.
    let store = server.service.store().clone();
    store
        .save(&InstallationRecord {
            token: InstallationToken::parse(&fake_token(7)).expect("a token"),
            consent: ConsentReceipt::now(timer.now_unix()).expect("in range"),
            stopped: None,
        })
        .expect("save the installation");

    // Events from another process, through the route.
    for index in [0, 1, 1, 2] {
        let (status, body) = server
            .post(
                Some(format!("AhUiToken {}", server.gui_token())),
                event(index).to_json_bytes().expect("wire"),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    }
    // The hour ends; the preview closes it and shows the final bytes.
    timer.set(hour("2026-10-23T15:00:00Z") + 30);
    let preview = server.preview().await;
    assert_eq!(preview["mode"], "send");
    let previewed: Vec<Vec<u8>> = preview["reports"]
        .as_array()
        .expect("reports")
        .iter()
        .map(|report| report.as_str().expect("a string").as_bytes().to_vec())
        .collect();
    assert_eq!(previewed.len(), 3, "three aggregation keys");
    assert_eq!(
        fixture.report_requests().len(),
        0,
        "nothing sent before the cycle"
    );

    // One sender cycle, with the gate rebuilt from the configuration.
    let mut sender = Sender::new(
        HttpTransport::new().expect("transport"),
        store.clone(),
        timer.clone(),
        Box::new(SeededRandom::new(11)),
    );
    let service = Arc::clone(&server.service);
    let summary = sender.run_cycle_with(service.outbox(), &|| service.refresh_gate()).await;
    assert_eq!(summary.delivered, 3, "{summary:?}");

    let sent: Vec<Vec<u8>> =
        fixture.report_requests().into_iter().map(|request| request.body).collect();
    assert_eq!(
        sent, previewed,
        "preview printed exactly the bytes later sent"
    );
    assert!(
        fixture.report_requests().iter().all(|request| request.valid == Some(true)),
        "the real validator accepted every body"
    );
    let logged = store.log().read_lines().expect("log");
    assert_eq!(logged.len(), 3);
    for (line, bytes) in logged.iter().zip(&previewed) {
        assert!(
            line.contains(std::str::from_utf8(bytes).expect("utf-8")),
            "the log holds the bytes"
        );
    }
    let after = server.preview().await;
    assert_eq!(
        after["reports"].as_array().map(Vec::len),
        Some(0),
        "drained"
    );
}
