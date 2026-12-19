// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device daemon's read-through relay to the hub forwards no caller
//! credential and takes no target from the request (milestone AL40 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § "Pull: every display surface from
//! the hub", "The daemon's relay", and § Security).
//!
//! Two real servers on loopback TCP, each a `RestHarness` (the real
//! `ah-rest-server` over a real database): the **hub**, authenticating with a
//! named per-client API key, and the **daemon**, whose relay
//! (`account_limits::relay::HubRelaySetup`) reads the hub through the
//! production reader and transport with that key, as the daemon runtime
//! wires it from its catalog entry. The caller reads the daemon with its GUI
//! token, as the Electron app does, adding a cookie, a `Host` header and
//! `?hub=` / `?url=` parameters that name another server.
//!
//! # Mocks
//!
//! None of the components under test is replaced. A byte-recording TCP relay
//! sits between the daemon and the hub, so the requests the daemon actually
//! sent can be read: it forwards every byte unchanged in both directions,
//! keeps a copy of what the daemon sends, and answers nothing itself
//! (justification: the hub's requests are built inside the daemon process,
//! and the wire is the only place to read them as sent). Every account,
//! device and key is an invented fixture.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_account_limits::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowStatus, WindowValues,
};
use ah_account_limits_hub::{
    HubChoice, HubResolution, HubTarget, ReaderSettings, RestHubTransport,
};
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, types::AccountRegistry};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database};
use ah_rest_api_contract::{
    ACCOUNT_LIMITS_HUB_ANSWER_MAX_BYTES, AccountLimitsList, view_origin, view_reason,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::ServerConfig;
use ah_rest_server::account_limits::relay::HubRelaySetup;
use ah_rest_server::config::AcpConfig;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use futures::StreamExt as _;

/// The daemon's own key for the hub (its catalog entry's).
const DAEMON_KEY: &str = "al40-invented-daemon-key-3f9a";
/// A cookie the caller sends; it must never reach the hub.
const CALLER_COOKIE: &str = "ah_webui_session=al40-invented-caller-cookie-81bd";
/// A server the caller names; nothing may reach it or name it upstream.
const OTHER_TARGET: &str = "al40-elsewhere.invalid";
/// A `Host` the daemon answers (a loopback name) naming another address.
const ANSWERED_OTHER_HOST: &str = "localhost:9";
const HUB_ACCOUNT: &str = "claude:al40-hub-account";
const HUB_DEVICE: &str = "a40f0000000000000000000000000003";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn reading(account: &str) -> WindowObservation {
    let observed = now_ms() - 60_000;
    WindowObservation {
        values: WindowValues {
            account_id: account.to_string(),
            agent: "claude".to_string(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: WindowKind::Rolling5h,
            scope: String::new(),
            label: None,
            used_percent: Some(41.0),
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: Some(observed + 3_600_000),
            window_seconds: None,
            observed_at_ms: observed,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".to_string()),
            device_id: HUB_DEVICE.to_string(),
            observation_id: ObservationId::derived(observed, account.as_bytes()),
        },
        observed_at_raw_ms: observed,
        reset_basis: ResetBasis::Absolute,
    }
}

async fn record(db: &Database, account: &str) {
    AccountLimitStore::new(db.pool())
        .record_observation(DEFAULT_TENANT_ID, &reading(account), None, now_ms())
        .await
        .expect("record an observation");
}

fn base_config() -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind address"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    }
}

/// A hub knowing the daemon's named key, whose own registry is `registry`.
async fn start_hub(registry: Option<CredentialsConfig>) -> RestHarness {
    RestHarness::start_with_config(
        Arc::new(TestTaskController::new()),
        ServerConfig {
            named_api_keys: Some(
                ah_rest_server::auth::NamedApiKeys::new([(
                    "workstation-b".to_string(),
                    DAEMON_KEY.to_string(),
                )])
                .expect("named keys"),
            ),
            credential_registry: registry,
            ..base_config()
        },
    )
    .await
}

/// A registry in `dir` holding `names`.
async fn registry_of(
    dir: &std::path::Path,
    names: impl Iterator<Item = String>,
) -> CredentialsConfig {
    let credentials = CredentialsConfig {
        storage_path: Some(dir.join("credentials")),
        ..CredentialsConfig::default()
    };
    let mut registry = AccountRegistry::new();
    for name in names {
        registry.add_account(Account::new(name, AgentSoftware::Claude));
    }
    ah_credentials::storage::save_registry(&credentials, &registry)
        .await
        .expect("write the registry");
    credentials
}

/// A loopback TCP relay to `upstream` that keeps what its clients send.
struct RecordingRelay {
    port: u16,
    requests: Arc<Mutex<Vec<u8>>>,
    accept: tokio::task::JoinHandle<()>,
}

impl RecordingRelay {
    async fn start(upstream: u16) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let sink = requests.clone();
        let accept = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let sink = sink.clone();
                tokio::spawn(async move {
                    let Ok(server) = tokio::net::TcpStream::connect(("127.0.0.1", upstream)).await
                    else {
                        return;
                    };
                    let (client_read, client_write) = client.into_split();
                    let (server_read, server_write) = server.into_split();
                    let up = Self::pipe(client_read, server_write, Some(sink));
                    let down = Self::pipe(server_read, client_write, None);
                    let _ = tokio::join!(up, down);
                });
            }
        });
        Self {
            port,
            requests,
            accept,
        }
    }

    async fn pipe(
        mut from: tokio::net::tcp::OwnedReadHalf,
        mut to: tokio::net::tcp::OwnedWriteHalf,
        sink: Option<Arc<Mutex<Vec<u8>>>>,
    ) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = match from.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            if let Some(sink) = &sink {
                sink.lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .extend_from_slice(&buffer[..read]);
            }
            if to.write_all(&buffer[..read]).await.is_err() {
                break;
            }
        }
        let _ = to.shutdown().await;
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// What the daemon sent, as text (HTTP/1.1 heads and no bodies: every
    /// relayed read is a GET).
    fn requests(&self) -> String {
        String::from_utf8_lossy(&self.requests.lock().unwrap_or_else(|p| p.into_inner()))
            .into_owned()
    }
}

impl Drop for RecordingRelay {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

fn port_of(url: &str) -> u16 {
    url.rsplit(':')
        .next()
        .and_then(|port| port.trim_end_matches('/').parse().ok())
        .expect("port")
}

/// The hub the daemon's relay reads: switchable, as a configuration change
/// is.
type Choice = Arc<Mutex<HubChoice>>;

fn target(name: &str, url: &str) -> HubChoice {
    let client = RestClient::from_url(url, AuthConfig::with_api_key(DAEMON_KEY)).expect("client");
    HubChoice::Hub(HubTarget {
        name: name.to_string(),
        identity: format!("{name}\n{url}"),
        transport: Arc::new(RestHubTransport::new(client).expect("transport")),
    })
}

/// A daemon relaying to whichever hub `choice` names.
async fn daemon(choice: Choice, registry: CredentialsConfig) -> RestHarness {
    let setup = HubRelaySetup::new(
        Arc::new(move || HubResolution {
            choice: choice.lock().unwrap_or_else(|p| p.into_inner()).clone(),
            settings: ReaderSettings {
                hub_timeout: Duration::from_secs(10),
                fallback_max_age: Duration::from_secs(3600),
            },
        }),
        Arc::new(now_ms),
    );
    RestHarness::start_with_config(
        Arc::new(TestTaskController::new()),
        ServerConfig {
            credential_registry: Some(registry),
            account_limits_device_id: Some("a40a0000000000000000000000000004".to_string()),
            account_limits_hub: Some(setup),
            ..base_config()
        },
    )
    .await
}

#[tokio::test]
async fn e2e_al40_the_relay_forwards_no_caller_credential_and_no_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = start_hub(None).await;
    record(&hub.db, HUB_ACCOUNT).await;
    let recorder = RecordingRelay::start(port_of(&hub.rest_url)).await;
    let choice: Choice = Arc::new(Mutex::new(target("hub-a", &recorder.url())));
    let daemon_registry = registry_of(
        &dir.path().join("daemon"),
        ["al40-daemon-account".to_string()].into_iter(),
    )
    .await;
    let daemon = daemon(choice.clone(), daemon_registry).await;
    let caller_token = daemon.gui_authorization();
    let http = reqwest::Client::new();
    let get = |path: &str| {
        http.get(format!("{}/api/v1/account-limits{path}", daemon.rest_url))
            .header(reqwest::header::AUTHORIZATION, &caller_token)
            .header(reqwest::header::COOKIE, CALLER_COOKIE)
            // A host the daemon answers that is not its address: the view
            // does not follow what the request names. (A host it does not
            // answer to is refused before any handler; SEC-858.)
            .header(reqwest::header::HOST, ANSWERED_OTHER_HOST)
    };

    // The list: the hub's view, whatever the request names.
    let hostile =
        format!("?hub=http://{OTHER_TARGET}/&url=http://{OTHER_TARGET}/&provider=anthropic");
    let response = get(&hostile).send().await.expect("the daemon's list");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let list: AccountLimitsList = response.json().await.expect("a list");
    let view = list.view.clone().expect("a view");
    assert_eq!(view.origin, view_origin::HUB);
    assert_eq!(view.hub.as_deref(), Some("hub-a"));
    assert!(
        list.accounts.iter().any(|a| a.account_id == HUB_ACCOUNT),
        "{list:?}"
    );
    assert!(
        !list.accounts.iter().any(|a| a.account_id == "claude:al40-daemon-account"),
        "the hub's list, not the daemon's registry"
    );

    // The one-account answer, the history and the stream, the same way.
    let account = get(&format!("/{}", HUB_ACCOUNT.replace(':', "%3A")))
        .send()
        .await
        .expect("one account");
    assert_eq!(account.status(), reqwest::StatusCode::OK);
    let account: serde_json::Value = account.json().await.expect("json");
    assert_eq!(account["view"]["origin"], "hub");
    let history = get(&format!(
        "/{}/history?window_kind=rolling_5h&url=http://{OTHER_TARGET}/",
        HUB_ACCOUNT.replace(':', "%3A")
    ))
    .send()
    .await
    .expect("the history");
    assert_eq!(history.status(), reqwest::StatusCode::OK);
    let history: serde_json::Value = history.json().await.expect("json");
    assert_eq!(history["view"]["origin"], "hub");
    // The daemon validates a forwarded query itself.
    let bad = get(&format!(
        "/{}/history?window_kind=fortnightly",
        HUB_ACCOUNT.replace(':', "%3A")
    ))
    .send()
    .await
    .expect("a bad history request");
    assert_eq!(bad.status(), reqwest::StatusCode::BAD_REQUEST);
    let events = get(&format!("/events?hub=http://{OTHER_TARGET}/"))
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .send()
        .await
        .expect("the stream");
    assert_eq!(events.status(), reqwest::StatusCode::OK);
    let mut body = events.bytes_stream();
    let mut seen = String::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !(seen.contains("event: snapshot") && seen.contains("\n\n")) {
            let chunk = body.next().await.expect("a frame").expect("bytes");
            seen.push_str(&String::from_utf8_lossy(&chunk));
        }
    })
    .await
    .expect("a snapshot");
    assert!(seen.contains("\"origin\":\"hub\""), "{seen}");
    drop(body);

    // What reached the hub: the daemon's own key on every request, and
    // nothing of the caller's.
    let sent = recorder.requests();
    let request_lines: Vec<&str> = sent.lines().filter(|line| line.starts_with("GET ")).collect();
    assert!(request_lines.len() >= 4, "{sent}");
    let heads: Vec<&str> = sent.split("\r\n\r\n").filter(|head| head.starts_with("GET ")).collect();
    for head in &heads {
        assert!(
            head.to_lowercase().contains(&format!(
                "authorization: apikey {}",
                DAEMON_KEY.to_lowercase()
            )),
            "a relayed read without the daemon's key: {head}"
        );
    }
    let caller_secret = caller_token.split_whitespace().last().expect("the token");
    for forbidden in [
        caller_secret,
        "ah_webui_session",
        CALLER_COOKIE,
        OTHER_TARGET,
        "AhUiToken",
    ] {
        assert!(
            !sent.contains(forbidden),
            "{forbidden} reached the hub:\n{sent}"
        );
    }
    assert!(
        request_lines
            .iter()
            .all(|line| !line.contains("hub=") && !line.contains("url="))
    );
    assert!(
        request_lines.iter().any(|line| line.contains("provider=anthropic")),
        "the route's own parameters are forwarded: {request_lines:?}"
    );

    // `?view=local` stays on the daemon; any other value is refused.
    let before = recorder.requests().len();
    let local: AccountLimitsList =
        get("?view=local").send().await.expect("local").json().await.expect("a list");
    assert_eq!(
        local.view.as_ref().map(|v| v.origin.as_str()),
        Some(view_origin::LOCAL)
    );
    assert!(local.accounts.iter().any(|a| a.account_id == "claude:al40-daemon-account"));
    assert_eq!(
        recorder.requests().len(),
        before,
        "a local read reaches no hub"
    );
    let refused = get("?view=hub-b").send().await.expect("view");
    assert_eq!(refused.status(), reqwest::StatusCode::BAD_REQUEST);

    // An answer above 8 MiB is refused and served as the `unavailable`
    // fallback: a hub whose registry lists enough long-named accounts.
    // Account names are at most 64 characters (`ah_credentials::validation`).
    let names = (0..12000).map(|n| format!("al40-oversized-{n:05}-{}", "x".repeat(43)));
    let big_registry = registry_of(&dir.path().join("big-hub"), names).await;
    let big = start_hub(Some(big_registry)).await;
    let direct = http
        .get(format!("{}/api/v1/account-limits", big.rest_url))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("ApiKey {DAEMON_KEY}"),
        )
        .send()
        .await
        .expect("the big hub's list")
        .bytes()
        .await
        .expect("its body");
    assert!(
        direct.len() > ACCOUNT_LIMITS_HUB_ANSWER_MAX_BYTES,
        "vacuity: the hub's own answer is {} bytes",
        direct.len()
    );
    *choice.lock().unwrap_or_else(|p| p.into_inner()) = target("hub-big", &big.rest_url);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let oversized: AccountLimitsList =
        get("").send().await.expect("the daemon's list").json().await.expect("a list");
    let view = oversized.view.expect("a view");
    assert_eq!(view.origin, view_origin::LOCAL_FALLBACK, "{view:?}");
    assert_eq!(view.reason.as_deref(), Some(view_reason::UNAVAILABLE));
    assert_eq!(view.hub.as_deref(), Some("hub-big"));
    assert!(oversized.accounts.iter().any(|a| a.account_id == "claude:al40-daemon-account"));
    // The same bound holds on the stream: the big hub's snapshot event is
    // refused by the transport's SSE decoder, never read whole.
    let transport = RestHubTransport::new(
        RestClient::from_url(&big.rest_url, AuthConfig::with_api_key(DAEMON_KEY)).expect("client"),
    )
    .expect("transport");
    let mut upstream = ah_account_limits_hub::HubTransport::stream(
        &transport,
        "api/v1/account-limits/events",
        ACCOUNT_LIMITS_HUB_ANSWER_MAX_BYTES,
        std::time::Instant::now() + std::time::Duration::from_secs(30),
    )
    .await
    .expect("the big hub's stream opens");
    let refused = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match upstream.next().await {
                Some(Ok(ah_rest_client::event_stream::SseItem::Comment(_))) => {}
                other => return other,
            }
        }
    })
    .await
    .expect("the stream's first event");
    assert!(
        matches!(
            refused,
            Some(Err(ah_account_limits_hub::TransportError::TooLarge))
        ),
        "{refused:?}"
    );

    daemon.shutdown();
    big.shutdown();
    hub.shutdown();
}
