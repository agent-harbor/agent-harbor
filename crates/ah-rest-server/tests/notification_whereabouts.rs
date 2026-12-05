// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Notification-Routing milestone A.10a (UI-Broker
//! M1a): client attention reports and the `presence_state` route filter
//! (`specs/UI-Introspection-and-Steering-Broker.md` § Client Attention
//! Reports; `specs/Notification-Routing.md` § Whereabouts). Verification
//! entries from `milestones/Notification-Routing.milestones.org` § A.10a:
//!
//!   1. presence_device_at_screen_follows_reports
//!   2. presence_state_filter_matches_active_and_idle
//!
//! and from § A.12 (lock and idle from ah-background):
//!
//!   3. background_lock_applies_only_to_same_session_clients
//!   4. a_background_report_with_unknown_idle_gives_no_input
//!
//! **The one substituted component.** In test 2 the route the filter picks
//! delivers to a webhook whose receiver is a loopback `wiremock` server, used
//! only to see which route fired; webhook delivery itself is A.7's and tested
//! there. Everything else — the REST surface, the attention state, the
//! resolver and router — is the production code over a real SQLite file.

use ah_local_db::DEFAULT_TENANT_ID;
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use chrono::Utc;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_notif_whereabouts_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

struct Booted {
    addr: String,
    state: ah_rest_server::state::AppState,
    _serve: tokio::task::JoinHandle<()>,
}

async fn boot() -> Booted {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new(config.clone()).await.expect("deps");
    let state = deps.into_state();
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    Booted {
        addr,
        state,
        _serve: serve,
    }
}

fn report(device: &str, visible: bool, input_secs_ago: i64, locked: Option<bool>) -> Value {
    json!({
        "device_id": device,
        "device_label": "Test laptop",
        "surface": "webui",
        "front_end_id": "ah-webui",
        "visible": visible,
        "focused": visible,
        "last_input_at": (Utc::now() - chrono::Duration::seconds(input_secs_ago)).to_rfc3339(),
        "locked": locked,
        "push_subscription_id": null,
    })
}

async fn put(http: &reqwest::Client, addr: &str, client: &str, body: &Value) -> reqwest::Response {
    http.put(format!(
        "http://{addr}/api/v1/ui/clients/{client}?user_id=alice"
    ))
    .json(body)
    .send()
    .await
    .expect("put report")
}

fn present(boot: &Booted, idle_secs: u64) -> Vec<String> {
    boot.state
        .notification_screens
        .present_at(
            DEFAULT_TENANT_ID,
            "alice",
            Duration::from_secs(idle_secs),
            Utc::now(),
        )
        .into_iter()
        .map(|s| s.client_id)
        .collect()
}

// ---------------------------------------------------------------------------
// 1. presence_device_at_screen_follows_reports
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn presence_device_at_screen_follows_reports() {
    let boot = boot().await;
    let http = reqwest::Client::new();

    let resp = put(
        &http,
        &boot.addr,
        "tab-1",
        &report("laptop", true, 2, Some(false)),
    )
    .await;
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let lease: Value = resp.json().await.unwrap();
    assert_eq!(lease, json!({ "lease_secs": 60, "report_every_secs": 20 }));
    assert_eq!(present(&boot, 120), ["tab-1"]);

    // A second client on the same device counts with it; both stay present.
    put(
        &http,
        &boot.addr,
        "tui-1",
        &report("laptop", false, 1, None),
    )
    .await;
    assert_eq!(
        present(&boot, 120),
        ["tab-1"],
        "a hidden client is not a screen, but its input counts for the device"
    );

    // Hidden: away.
    put(
        &http,
        &boot.addr,
        "tab-1",
        &report("laptop", false, 1, Some(false)),
    )
    .await;
    assert!(present(&boot, 120).is_empty());

    // Visible but idle past the limit: away (and present again under a longer limit).
    put(
        &http,
        &boot.addr,
        "tab-1",
        &report("laptop", true, 600, Some(false)),
    )
    .await;
    http.delete(format!(
        "http://{}/api/v1/ui/clients/tui-1?user_id=alice",
        boot.addr
    ))
    .send()
    .await
    .unwrap();
    assert!(present(&boot, 120).is_empty());
    assert_eq!(present(&boot, 900), ["tab-1"]);

    // Locked: away at once.
    put(
        &http,
        &boot.addr,
        "tab-1",
        &report("laptop", true, 1, Some(true)),
    )
    .await;
    assert!(present(&boot, 120).is_empty());

    // A clock running ahead cannot keep a device present into the future.
    put(
        &http,
        &boot.addr,
        "tab-1",
        &report("laptop", true, -3600, Some(false)),
    )
    .await;
    assert_eq!(present(&boot, 120), ["tab-1"]);

    // Withdrawn: away.
    let del = http
        .delete(format!(
            "http://{}/api/v1/ui/clients/tab-1?user_id=alice",
            boot.addr
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), reqwest::StatusCode::NO_CONTENT);
    assert!(present(&boot, 120).is_empty());

    // Privacy: a report with document data is refused; so is one with no user.
    let mut leaky = report("laptop", true, 1, None);
    leaky["document"] = json!("/home/alice/secret.rs");
    assert_eq!(
        put(&http, &boot.addr, "tab-1", &leaky).await.status(),
        reqwest::StatusCode::UNPROCESSABLE_ENTITY
    );
    assert!(present(&boot, 120).is_empty());
    // With no user named, a single-user daemon counts the report for its one user.
    let anonymous = http
        .put(format!("http://{}/api/v1/ui/clients/tab-9", boot.addr))
        .json(&report("desk", true, 1, None))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), reqwest::StatusCode::OK);
    let local: Vec<String> = boot
        .state
        .notification_screens
        .present_at(
            DEFAULT_TENANT_ID,
            "local-user",
            Duration::from_secs(120),
            Utc::now(),
        )
        .into_iter()
        .map(|s| s.client_id)
        .collect();
    assert_eq!(local, ["tab-9"]);
}

// ---------------------------------------------------------------------------
// 2. presence_state_filter_matches_active_and_idle
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn presence_state_filter_matches_active_and_idle() {
    let boot = boot().await;
    let http = reqwest::Client::new();
    let receiver = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&receiver)
        .await;

    // While the user is at a screen, TaskCompletion goes to the webhook;
    // otherwise the lower-priority route sends it to the inbox.
    for (priority, presence, sink, config) in [
        (
            100,
            json!("active"),
            json!({ "kind": "webhook" }),
            json!({ "url": format!("{}/hook", receiver.uri()), "secret_value": "test-secret", "signature_scheme": "hmac_sha256", "timeout_secs": 5, "retry_policy": { "max_attempts": 1, "backoff": "none" } }),
        ),
        (10, Value::Null, json!({ "kind": "webui_inbox" }), json!({})),
    ] {
        let mut filter = json!({ "kind": { "kind": "any_of", "kinds": ["TaskCompletion"] } });
        if !presence.is_null() {
            filter["presence_state"] = presence;
        }
        let resp = http
            .post(format!("http://{}/api/v1/notification-routes", boot.addr))
            .json(&json!({
                "owner_scope": "tenant",
                "owner_id": DEFAULT_TENANT_ID,
                "match_filter": filter,
                "sink_kind": sink,
                "sink_config": config,
                "priority": priority,
                "fanout": "first_available",
                "enabled": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::CREATED,
            "{}",
            resp.text().await.unwrap_or_default()
        );
    }

    let publish = || async {
        let resp = http
            .post(format!("http://{}/api/v1/notifications", boot.addr))
            .json(&json!({
                "recipient": { "kind": "user", "id": "alice" },
                "kind": "TaskCompletion",
                "urgency": "Medium",
                "source": { "kind": "infrastructure", "component": "tests" },
                "payload": { "title": "done", "body": "b", "body_format": "text", "attachments": [], "extras": {} },
                "expect_response": false,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    };

    // Idle (nobody has reported): the inbox route.
    publish().await;
    assert!(receiver.received_requests().await.unwrap().is_empty());

    // At the screen: the presence_state=active route.
    put(
        &http,
        &boot.addr,
        "tab-1",
        &report("laptop", true, 1, Some(false)),
    )
    .await;
    publish().await;
    assert_eq!(receiver.received_requests().await.unwrap().len(), 1);

    // Away again: the inbox route.
    put(
        &http,
        &boot.addr,
        "tab-1",
        &report("laptop", false, 1, Some(false)),
    )
    .await;
    publish().await;
    assert_eq!(receiver.received_requests().await.unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// 3. background_lock_applies_only_to_same_session_clients
// ---------------------------------------------------------------------------
/// ah-background's report (`surface: "background"`) applies only to the
/// clients that echo its OS login session id (Notification-Routing.md
/// § Whereabouts, "Lock and idle from ah-background"): its lock makes them
/// away, and input anywhere in that session keeps them at the screen. A client
/// outside the session (a TUI over SSH) keeps its own signals, and the
/// background report is never a screen itself.
#[tokio::test(flavor = "multi_thread")]
async fn background_lock_applies_only_to_same_session_clients() {
    let boot = boot().await;
    let http = reqwest::Client::new();
    const SESSION: &str = "login-session-7";
    let linked = |input_secs_ago: i64| {
        let mut r = report("laptop-browser", true, input_secs_ago, None);
        r["os_session_id"] = json!(SESSION);
        r
    };
    let ssh_tui = |input_secs_ago: i64| {
        let mut r = report("laptop-tui", true, input_secs_ago, None);
        r["surface"] = json!("tui");
        r["front_end_id"] = json!("ah-tui");
        r
    };
    let background = |locked: Option<bool>, idle_secs: i64| {
        let mut r = report("laptop-background", true, idle_secs, locked);
        r["surface"] = json!("background");
        r["front_end_id"] = json!("ah-gui");
        r["os_session_id"] = json!(SESSION);
        r
    };
    for (client, body) in [
        ("tab", linked(5)),
        ("tui-ssh", ssh_tui(5)),
        ("bg", background(Some(false), 5)),
    ] {
        assert_eq!(put(&http, &boot.addr, client, &body).await.status(), 200);
    }
    let mut at = present(&boot, 120);
    at.sort();
    assert_eq!(
        at,
        vec!["tab".to_string(), "tui-ssh".to_string()],
        "the background report is never a screen"
    );

    // The session locks: the linked tab is away, the SSH TUI is not.
    put(&http, &boot.addr, "bg", &background(Some(true), 5)).await;
    assert_eq!(present(&boot, 120), vec!["tui-ssh".to_string()]);

    // It unlocks: the tab is back.
    put(&http, &boot.addr, "bg", &background(Some(false), 5)).await;
    let mut at = present(&boot, 120);
    at.sort();
    assert_eq!(at, vec!["tab".to_string(), "tui-ssh".to_string()]);

    // Nobody touched either client for 10 minutes, but the user typed in
    // another application 5 s ago: the linked tab is at the screen, the
    // SSH TUI is idle.
    put(&http, &boot.addr, "tab", &linked(600)).await;
    put(&http, &boot.addr, "tui-ssh", &ssh_tui(600)).await;
    put(&http, &boot.addr, "bg", &background(Some(false), 5)).await;
    assert_eq!(present(&boot, 120), vec!["tab".to_string()]);

    // A background report that cannot tell the lock (`null`) locks nobody.
    put(&http, &boot.addr, "bg", &background(None, 5)).await;
    assert_eq!(present(&boot, 120), vec!["tab".to_string()]);
}

// ---------------------------------------------------------------------------
// 4. a_background_report_with_unknown_idle_gives_no_input
// ---------------------------------------------------------------------------
/// Where the OS cannot tell the idle time (a Wayland session), ah-background
/// sends `last_input_at: null` (UI-Introspection-and-Steering-Broker.md
/// § Client Attention Reports; Notification-Routing.md § Whereabouts). The
/// report is accepted, its lock still applies, and it gives the linked
/// clients no input: a tab idle for 10 minutes stays idle.
#[tokio::test(flavor = "multi_thread")]
async fn a_background_report_with_unknown_idle_gives_no_input() {
    let boot = boot().await;
    let http = reqwest::Client::new();
    const SESSION: &str = "login-session-9";
    let mut tab = report("laptop-browser", true, 600, None);
    tab["os_session_id"] = json!(SESSION);
    let background = |locked: Option<bool>| {
        let mut r = report("laptop-background", true, 0, locked);
        r["surface"] = json!("background");
        r["front_end_id"] = json!("ah-gui");
        r["os_session_id"] = json!(SESSION);
        r["last_input_at"] = Value::Null;
        r
    };
    assert_eq!(put(&http, &boot.addr, "tab", &tab).await.status(), 200);
    let resp = put(&http, &boot.addr, "bg", &background(Some(false))).await;
    assert_eq!(resp.status(), 200, "a null last_input_at is accepted");
    assert!(
        present(&boot, 120).is_empty(),
        "unknown idle gives the idle tab no input"
    );
    // The tab's own recent input still counts; the background lock still applies.
    let mut fresh = tab.clone();
    fresh["last_input_at"] = json!(Utc::now().to_rfc3339());
    put(&http, &boot.addr, "tab", &fresh).await;
    assert_eq!(present(&boot, 120), vec!["tab".to_string()]);
    put(&http, &boot.addr, "bg", &background(Some(true))).await;
    assert!(
        present(&boot, 120).is_empty(),
        "the lock applies even with unknown idle"
    );
}
