// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Notification-Routing Milestone A.3.
//!
//! Exercises the route resolution engine end-to-end via the publish REST
//! endpoint, verifying scope precedence (DelegatedAgent → User → Tenant →
//! BuiltInDefault), match-filter semantics, and FanoutMode behaviour.
//! Verification entries from
//! `specs/Public/Notification-Routing.milestones.org` § A.3:
//!
//!   1. route_precedence_user_overrides_tenant
//!   2. route_precedence_delegated_agent_overrides_user
//!   3. builtin_critical_fans_out
//!   4. match_filter_urgency_min
//!   5. fanout_all_matching
//!   6. route_time_of_day_filter
//!
//! For tests that need a second sink (so we can verify the right one was
//! picked), we register a tiny `CountingSink` against `SinkKind::Webhook`
//! after the server boots — A.4/A.5/A.7 will replace this with their
//! real sinks, but for A.3 a counting stub is sufficient to assert the
//! resolver/router selection without depending on a real network sink.
//!
//! All tests use the per-test SQLite file pattern (NOT `:memory:`) per
//! the WhatsApp M2 aliasing-bug rule.

use ah_local_db::DEFAULT_TENANT_ID;
use ah_notification_routing::model::{
    ContentFormat, Delivery, DeliveryReceipt, FanoutMode, MatchFilter, Notification,
    NotificationKind, NotificationRoute, OwnerScope, SinkCapabilities, SinkKind, Urgency,
};
use ah_notification_routing::resolver::RouteResolver;
use ah_notification_routing::sink::{Sink, SinkError};
use ah_notification_routing::sinks::{WEBUI_INBOX_SINK_ID, WebUiInboxSink};
use ah_notification_routing::store::NotificationStore;
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use async_trait::async_trait;
use chrono::{Duration, NaiveTime, TimeZone, Timelike, Utc};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use uuid::Uuid;

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Per-test fresh sqlite file path.  Matches the pattern used in the
/// other notification-routing integration tests — never `:memory:`.
fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_notif_routing_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

// ---------------------------------------------------------------------------
// Counting sink — used so tests can assert the router picked a non-webui
// sink without depending on a real network adapter.
// ---------------------------------------------------------------------------

const COUNTING_SINK_ID: &str = "counting_webhook";

#[derive(Default)]
struct CountingSink {
    deliveries: AtomicUsize,
}

impl CountingSink {
    fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    fn deliver_count(&self) -> usize {
        self.deliveries.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Sink for CountingSink {
    fn sink_id(&self) -> &str {
        COUNTING_SINK_ID
    }
    fn sink_kind(&self) -> SinkKind {
        SinkKind::Webhook
    }
    fn capabilities(&self) -> SinkCapabilities {
        SinkCapabilities {
            supports_rich_content: true,
            supports_attachments: false,
            supports_interactive_response: false,
            supports_retraction: false,
            max_payload_bytes: None,
            content_formats: vec![ContentFormat::Text],
        }
    }
    async fn deliver(
        &self,
        _n: &Notification,
        _d: &Delivery,
        _cfg: &serde_json::Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        self.deliveries.fetch_add(1, Ordering::SeqCst);
        Ok(DeliveryReceipt {
            external_ref: Some("counting".to_string()),
            ..DeliveryReceipt::default()
        })
    }
    async fn retract(&self, _d: &Delivery) -> Result<(), SinkError> {
        Ok(())
    }
    async fn is_available(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// Boot helpers
// ---------------------------------------------------------------------------

struct Booted {
    addr: String,
    /// Kept for ad-hoc DB inspection from inside tests — currently unused
    /// in any assertion, but cheap to carry and useful when debugging.
    #[allow(dead_code)]
    store: Arc<NotificationStore>,
    counting_sink: Arc<CountingSink>,
    _serve: tokio::task::JoinHandle<()>,
}

/// Boot a fresh server with the standard A.3 wiring (WebUiInboxSink +
/// resolver with shipped built-in defaults) and an additional
/// `CountingSink` registered against `SinkKind::Webhook` so tests can
/// observe which sink the router picked.  Caller gets back the bind
/// address, the shared NotificationStore handle, and the counting sink.
async fn boot_with_builtins(builtins: Vec<NotificationRoute>) -> Booted {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new(config.clone()).await.expect("deps");
    let mut state = deps.into_state();
    assert!(state.notification_routes.is_some(), "store must be wired");
    let store = state.notification_routes.clone().expect("store").clone();

    // Inject the counting sink into the registry so tests can assert
    // when the router picked a non-default sink.
    let counting_sink = Arc::new(CountingSink::new());
    state.notification_sinks.register(counting_sink.clone() as Arc<dyn Sink>);
    // Also re-register the WebUI inbox sink defensively (the deps
    // builder already did this, but if a future refactor changed that
    // ordering we'd silently lose default routing — the explicit
    // re-register keeps the test independent of boot wiring).
    state
        .notification_sinks
        .register(Arc::new(WebUiInboxSink::new(store.clone())) as Arc<dyn Sink>);

    // Override the resolver with the test-supplied built-in route set
    // so tests can either:
    //   (a) suppress the shipped catch-all so the router falls back to
    //       the hard-coded webui_inbox fallback (better isolates user/
    //       tenant tests from default-rule noise), or
    //   (b) install a tailored built-in (e.g. just the Critical fan-out)
    //       to focus the built-in test on one rule at a time.
    let resolver = Arc::new(RouteResolver::with_builtin_routes(store.clone(), builtins));
    state.notification_resolver = Some(resolver);

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    Booted {
        addr,
        store,
        counting_sink,
        _serve: serve,
    }
}

/// Build a sample notification body with kind / urgency / source overrides.
fn notif_body(kind: &str, urgency: &str, source: Value) -> Value {
    json!({
        "recipient": {"kind": "user", "id": "user-1"},
        "kind": kind,
        "urgency": urgency,
        "source": source,
        "payload": {
            "title": format!("t {kind}"),
            "body": "b",
            "body_format": "text",
            "attachments": [],
            "extras": {}
        },
        "expect_response": false
    })
}

fn infra_source() -> Value {
    json!({"kind": "infrastructure", "component": "tests"})
}

/// Create a route directly through the REST API.  Returns the route id.
async fn create_route_via_api(http: &reqwest::Client, addr: &str, body: Value) -> String {
    let url = format!("http://{addr}/api/v1/notification-routes");
    let resp = http.post(&url).json(&body).send().await.expect("post route");
    let status = resp.status();
    let bytes = resp.bytes().await.expect("bytes");
    assert_eq!(
        status,
        reqwest::StatusCode::CREATED,
        "POST route should 201; body={}",
        String::from_utf8_lossy(&bytes),
    );
    let v: Value = serde_json::from_slice(&bytes).expect("json");
    v.get("id").and_then(|s| s.as_str()).expect("id").to_string()
}

/// Helper: build the JSON body for a route that matches a specific kind
/// and points at the given sink kind value (`webui_inbox` or `webhook`).
fn route_body(
    scope: &str,
    owner_id: &str,
    kind: NotificationKind,
    sink_kind_value: Value,
    priority: i32,
    fanout: &str,
) -> Value {
    json!({
        "owner_scope": scope,
        "owner_id": owner_id,
        "match_filter": {
            "kind": {"kind": "any_of", "kinds": [kind]}
        },
        "sink_kind": sink_kind_value,
        "sink_config": {},
        "priority": priority,
        "fanout": fanout,
        "enabled": true
    })
}

/// Helper: fetch the deliveries for a notification by id and return
/// every sink_id that recorded a delivery.
async fn delivery_sinks(http: &reqwest::Client, addr: &str, id: &str) -> Vec<String> {
    let url = format!("http://{addr}/api/v1/notifications/{id}/deliveries");
    let resp = http.get(&url).send().await.expect("deliveries");
    let v: Value = resp.json().await.expect("json");
    v.as_array()
        .expect("array")
        .iter()
        .map(|d| d.get("sink_id").and_then(|s| s.as_str()).unwrap_or_default().to_string())
        .collect()
}

// ---------------------------------------------------------------------------
// 1. route_precedence_user_overrides_tenant
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn route_precedence_user_overrides_tenant() {
    // Empty built-ins so the user/tenant rules are the only candidates;
    // a missing scope match should fall through to the last-resort
    // webui_inbox, but for this test BOTH scopes have matching rules so
    // we don't reach the fallback.
    let boot = boot_with_builtins(Vec::new()).await;
    let http = reqwest::Client::new();

    // Tenant rule: route DraftApproval → webhook (CountingSink).
    let tenant_route = route_body(
        "tenant",
        DEFAULT_TENANT_ID,
        NotificationKind::DraftApproval,
        json!({"kind": "webhook"}),
        100,
        "first_available",
    );
    let _tenant_id = create_route_via_api(&http, &boot.addr, tenant_route).await;

    // User rule: route DraftApproval → webui_inbox.
    let user_route = route_body(
        "user",
        "user-1",
        NotificationKind::DraftApproval,
        json!({"kind": "webui_inbox"}),
        50,
        "first_available",
    );
    let _user_id = create_route_via_api(&http, &boot.addr, user_route).await;

    // Publish a DraftApproval notification.
    let body = notif_body("DraftApproval", "Medium", infra_source());
    let resp = http
        .post(format!("http://{}/api/v1/notifications", boot.addr))
        .json(&body)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let created: Value = resp.json().await.expect("json");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id").to_string();

    // Deliveries must point at webui_inbox only — the tenant rule must
    // NOT be added on top of the user rule.
    let sinks = delivery_sinks(&http, &boot.addr, &id).await;
    assert_eq!(
        sinks,
        vec![WEBUI_INBOX_SINK_ID.to_string()],
        "user-scope rule must terminate collection and select webui_inbox only",
    );
    // CountingSink must not have been invoked.
    assert_eq!(
        boot.counting_sink.deliver_count(),
        0,
        "tenant-scope webhook sink must NOT fire when user scope matches",
    );
}

// ---------------------------------------------------------------------------
// 2. route_precedence_delegated_agent_overrides_user
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn route_precedence_delegated_agent_overrides_user() {
    let boot = boot_with_builtins(Vec::new()).await;
    let http = reqwest::Client::new();

    // DelegatedAgent rule: DraftApproval → webhook (counting sink).
    let da_route = route_body(
        "delegated_agent",
        "agent-1",
        NotificationKind::DraftApproval,
        json!({"kind": "webhook"}),
        10,
        "first_available",
    );
    let _da_id = create_route_via_api(&http, &boot.addr, da_route).await;

    // User rule: DraftApproval → webui_inbox (with a HIGHER priority
    // than the DA rule on purpose — precedence must beat priority).
    let user_route = route_body(
        "user",
        "user-1",
        NotificationKind::DraftApproval,
        json!({"kind": "webui_inbox"}),
        1000,
        "first_available",
    );
    let _user_id = create_route_via_api(&http, &boot.addr, user_route).await;

    // Publish a notification whose source IS the delegated agent.
    let source = json!({"kind": "delegated_agent", "delegated_agent_id": "agent-1"});
    let body = notif_body("DraftApproval", "Medium", source);
    let resp = http
        .post(format!("http://{}/api/v1/notifications", boot.addr))
        .json(&body)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let created: Value = resp.json().await.expect("json");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id").to_string();

    let sinks = delivery_sinks(&http, &boot.addr, &id).await;
    assert_eq!(
        sinks,
        vec![COUNTING_SINK_ID.to_string()],
        "delegated-agent rule must win against user rule with higher priority",
    );
    assert_eq!(
        boot.counting_sink.deliver_count(),
        1,
        "counting sink must have received exactly one delivery",
    );
}

// ---------------------------------------------------------------------------
// 3. builtin_critical_fans_out
// ---------------------------------------------------------------------------
//
// With no user/tenant rules and built-in defaults active, a
// Critical-urgency notification must route via the `AllMatching` built-in
// fan-out rule.
//
// The shipped `builtin_routes()` set only targets `WebUiInbox` (since the
// PresenceAware sink hasn't landed yet), so observing one webui_inbox
// delivery is indistinguishable from a `FirstAvailable` selection — that
// outcome would happen with EITHER fanout mode when only one sink kind
// matches.  To actually prove `AllMatching` was honored we install a
// *custom* built-in route set:
//
//   * Route X: matches urgency_min=Critical, AllMatching → WebUiInbox.
//   * Route Y: matches urgency_min=Critical, AllMatching → Webhook
//     (CountingSink).
//
// Both routes live in the same `BuiltInDefault` scope, so the resolver
// returns both; the router then walks `AllMatching` and fans out to BOTH
// sinks.  If the router had used `FirstAvailable`, exactly one of the two
// sinks would have received the delivery and the assertion below would
// fail.  This makes the test discriminating: the only way for both
// CountingSink AND WebUiInbox to receive the same notification is if the
// router honored AllMatching.
#[tokio::test(flavor = "multi_thread")]
async fn builtin_critical_fans_out() {
    // Construct a custom built-in route set: two AllMatching rules, both
    // matching urgency_min=Critical, pointing at the two distinct sink
    // kinds we have registered (WebUiInbox + Webhook/CountingSink).
    let ts = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let critical_webui = NotificationRoute {
        id: Uuid::from_u128(0xc1a1_c1a1_c1a1_c1a1_c1a1_c1a1_c1a1_c1a1),
        tenant_id: "builtin".to_string(),
        owner_scope: OwnerScope::BuiltInDefault,
        owner_id: "builtin".to_string(),
        name: Some("test: critical → webui_inbox".to_string()),
        match_filter: MatchFilter {
            urgency_min: Some(Urgency::Critical),
            ..Default::default()
        },
        sink_kind: SinkKind::WebUiInbox,
        sink_config: serde_json::Value::Null,
        priority: 1000,
        fanout: FanoutMode::AllMatching,
        failover: None,
        enabled: true,
        created_at: ts,
        updated_at: ts,
    };
    let critical_webhook = NotificationRoute {
        id: Uuid::from_u128(0xc2a2_c2a2_c2a2_c2a2_c2a2_c2a2_c2a2_c2a2),
        tenant_id: "builtin".to_string(),
        owner_scope: OwnerScope::BuiltInDefault,
        owner_id: "builtin".to_string(),
        name: Some("test: critical → webhook".to_string()),
        match_filter: MatchFilter {
            urgency_min: Some(Urgency::Critical),
            ..Default::default()
        },
        sink_kind: SinkKind::Webhook,
        sink_config: serde_json::Value::Null,
        priority: 1000,
        fanout: FanoutMode::AllMatching,
        failover: None,
        enabled: true,
        created_at: ts,
        updated_at: ts,
    };
    let boot = boot_with_builtins(vec![critical_webui, critical_webhook]).await;
    let http = reqwest::Client::new();

    // No user/tenant rules; publish a Critical notification.
    let initial = boot.counting_sink.deliver_count();
    let body = notif_body("ErrorEscalation", "Critical", infra_source());
    let resp = http
        .post(format!("http://{}/api/v1/notifications", boot.addr))
        .json(&body)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let created: Value = resp.json().await.expect("json");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id").to_string();
    assert_eq!(
        created.get("state").and_then(|v| v.as_str()),
        Some("completed"),
        "Critical notification must reach completed via the built-in fan-out rule",
    );

    // AllMatching proof: BOTH sinks must have received the delivery.
    // A `FirstAvailable` selection would have produced exactly one
    // delivery row; observing two distinct sink_ids proves the
    // `AllMatching` code path was taken.
    let mut sinks = delivery_sinks(&http, &boot.addr, &id).await;
    sinks.sort();
    assert_eq!(
        sinks,
        vec![
            COUNTING_SINK_ID.to_string(),
            WEBUI_INBOX_SINK_ID.to_string()
        ],
        "AllMatching built-in must fan out to BOTH registered sinks; \
         observing a single sink here would indicate FirstAvailable",
    );
    assert_eq!(
        boot.counting_sink.deliver_count() - initial,
        1,
        "CountingSink must have received exactly one delivery as part of the fan-out",
    );
}

// ---------------------------------------------------------------------------
// 4. match_filter_urgency_min
// ---------------------------------------------------------------------------
//
// A route with `urgency_min = High` must match High and Critical
// notifications and skip Low / Medium.  We register a tenant-scoped rule
// that points DraftApproval/High+ → webhook (counting sink), then verify
// per-urgency that the counting sink fires only for High and Critical.
#[tokio::test(flavor = "multi_thread")]
async fn match_filter_urgency_min() {
    let boot = boot_with_builtins(Vec::new()).await;
    let http = reqwest::Client::new();

    // Tenant rule with urgency_min=High.
    let route = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {
            "urgency_min": "High"
        },
        "sink_kind": {"kind": "webhook"},
        "sink_config": {},
        "priority": 100,
        "fanout": "first_available",
        "enabled": true
    });
    let _id = create_route_via_api(&http, &boot.addr, route).await;

    // Counter snapshot before / after each publish.
    let initial = boot.counting_sink.deliver_count();
    for (urgency, expect_webhook) in [
        ("Low", false),
        ("Medium", false),
        ("High", true),
        ("Critical", true),
    ] {
        let body = notif_body("General", urgency, infra_source());
        let resp = http
            .post(format!("http://{}/api/v1/notifications", boot.addr))
            .json(&body)
            .send()
            .await
            .expect("post");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::CREATED,
            "urgency={urgency} should publish",
        );
        let created: Value = resp.json().await.expect("json");
        let id = created.get("id").and_then(|v| v.as_str()).expect("id").to_string();
        let sinks = delivery_sinks(&http, &boot.addr, &id).await;
        if expect_webhook {
            assert_eq!(
                sinks,
                vec![COUNTING_SINK_ID.to_string()],
                "urgency={urgency} should hit the webhook sink",
            );
        } else {
            // Falls through to the last-resort webui_inbox.
            assert_eq!(
                sinks,
                vec![WEBUI_INBOX_SINK_ID.to_string()],
                "urgency={urgency} should fall through to webui_inbox (no matching rule)",
            );
        }
    }
    let delta = boot.counting_sink.deliver_count() - initial;
    assert_eq!(
        delta, 2,
        "exactly two urgency-matching deliveries (High + Critical)",
    );
}

// ---------------------------------------------------------------------------
// 5. fanout_all_matching
// ---------------------------------------------------------------------------
//
// Multiple matching routes with AllMatching fanout: the resolver walks
// every matching route from the same scope, and the router fans out to
// the union of their sinks (deduplicated).  We register a tenant-scoped
// rule with AllMatching that routes to webhook, and rely on the
// shipped built-in catch-all (also AllMatching/Webui via the Critical
// path or the catch-all) — but to keep the test deterministic we build
// a custom built-in that uses AllMatching + WebUi so we get TWO
// deliveries.
#[tokio::test(flavor = "multi_thread")]
async fn fanout_all_matching() {
    // Two same-scope routes both matching the same notification, both
    // AllMatching, but pointing at DIFFERENT sinks.  Resolver collects
    // both; router fans out to both.
    let boot = boot_with_builtins(Vec::new()).await;
    let http = reqwest::Client::new();

    let route_webhook = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {},
        "sink_kind": {"kind": "webhook"},
        "sink_config": {},
        "priority": 100,
        "fanout": "all_matching",
        "enabled": true
    });
    let route_webui = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {},
        "sink_kind": {"kind": "webui_inbox"},
        "sink_config": {},
        "priority": 50,
        "fanout": "all_matching",
        "enabled": true
    });
    let _ = create_route_via_api(&http, &boot.addr, route_webhook).await;
    let _ = create_route_via_api(&http, &boot.addr, route_webui).await;

    let initial = boot.counting_sink.deliver_count();
    let body = notif_body("General", "Medium", infra_source());
    let resp = http
        .post(format!("http://{}/api/v1/notifications", boot.addr))
        .json(&body)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let created: Value = resp.json().await.expect("json");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id").to_string();

    let mut sinks = delivery_sinks(&http, &boot.addr, &id).await;
    sinks.sort();
    assert_eq!(
        sinks,
        vec![
            COUNTING_SINK_ID.to_string(),
            WEBUI_INBOX_SINK_ID.to_string()
        ],
        "AllMatching should fan out to BOTH sinks",
    );
    assert_eq!(
        boot.counting_sink.deliver_count() - initial,
        1,
        "counting sink delivered exactly once as part of the fanout",
    );
}

// ---------------------------------------------------------------------------
// 6. route_time_of_day_filter
// ---------------------------------------------------------------------------
//
// A route with a `time_of_day` window outside the current UTC time must
// NOT fire; the same rule inside the window must fire.  We build two
// tenant rules covering complementary windows and assert which one
// drives the delivery against the current UTC clock.
//
// To make the assertion deterministic regardless of when the test runs
// we compute the window relative to `Utc::now()`:
//   * "in window": [now-1h, now+1h]
//   * "out of window": a 1-hour window starting two hours in the future.
#[tokio::test(flavor = "multi_thread")]
async fn route_time_of_day_filter() {
    let boot = boot_with_builtins(Vec::new()).await;
    let http = reqwest::Client::new();

    let now = Utc::now();
    let in_start = (now - Duration::hours(1)).time();
    let in_end = (now + Duration::hours(1)).time();
    let out_start = (now + Duration::hours(2)).time();
    let out_end = (now + Duration::hours(3)).time();

    // In-window rule: route → webhook (counting sink).
    let in_rule = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {
            "time_of_day": {
                "start": format_hhmm(in_start),
                "end": format_hhmm(in_end),
                "timezone": "UTC"
            }
        },
        "sink_kind": {"kind": "webhook"},
        "sink_config": {},
        "priority": 200,
        "fanout": "first_available",
        "enabled": true
    });
    // Out-of-window rule with HIGHER priority — must lose because its
    // filter doesn't match the current time.
    let out_rule = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {
            "time_of_day": {
                "start": format_hhmm(out_start),
                "end": format_hhmm(out_end),
                "timezone": "UTC"
            }
        },
        "sink_kind": {"kind": "webhook"},
        "sink_config": {},
        "priority": 1000,
        "fanout": "first_available",
        "enabled": true
    });
    let _in_id = create_route_via_api(&http, &boot.addr, in_rule).await;
    let _out_id = create_route_via_api(&http, &boot.addr, out_rule).await;

    // Publish.
    let initial = boot.counting_sink.deliver_count();
    let body = notif_body("General", "Medium", infra_source());
    let resp = http
        .post(format!("http://{}/api/v1/notifications", boot.addr))
        .json(&body)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let created: Value = resp.json().await.expect("json");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id").to_string();

    let sinks = delivery_sinks(&http, &boot.addr, &id).await;
    assert_eq!(
        sinks,
        vec![COUNTING_SINK_ID.to_string()],
        "in-window rule must drive the delivery; out-of-window must not",
    );
    assert_eq!(
        boot.counting_sink.deliver_count() - initial,
        1,
        "in-window rule fired exactly once",
    );

    // Now, sanity: a notification published with the rules INVERTED
    // (in-window rule removed) should NOT hit the webhook — exercise the
    // out-of-window rule alone falls through to the last-resort
    // webui_inbox.
    //
    // We delete the in-window rule via REST and re-publish.
    let url = format!("http://{}/api/v1/notification-routes/{}", boot.addr, _in_id);
    let resp = http.delete(&url).send().await.expect("delete");
    assert_eq!(resp.status(), reqwest::StatusCode::NO_CONTENT);

    let count_before = boot.counting_sink.deliver_count();
    let body = notif_body("General", "Medium", infra_source());
    let resp = http
        .post(format!("http://{}/api/v1/notifications", boot.addr))
        .json(&body)
        .send()
        .await
        .expect("post-second");
    let created: Value = resp.json().await.expect("json");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id").to_string();
    let sinks = delivery_sinks(&http, &boot.addr, &id).await;
    assert_eq!(
        sinks,
        vec![WEBUI_INBOX_SINK_ID.to_string()],
        "only out-of-window rule remains; resolver falls through to webui_inbox",
    );
    assert_eq!(
        boot.counting_sink.deliver_count(),
        count_before,
        "counting sink must NOT have fired after the in-window rule was deleted",
    );
}

fn format_hhmm(t: NaiveTime) -> String {
    format!("{:02}:{:02}", t.hour(), t.minute())
}
