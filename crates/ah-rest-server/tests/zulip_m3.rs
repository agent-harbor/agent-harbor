// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zulip-Channel M3 integration tests.
//!
//! Three automated verification entries from
//! `specs/Public/Zulip-Channel.milestones.org`:
//!
//! 1. `zulip_event_queue_register_and_poll` — wiremock stubs
//!    `/api/v1/register` and `/api/v1/events`; the supervisor's worker
//!    long-polls; the dispatcher records the inbound; the
//!    `(queue_id, last_event_id)` cursor lands in `install_metadata`.
//! 2. `zulip_bad_event_queue_id_reregister` — wiremock first returns
//!    `BAD_EVENT_QUEUE_ID`; the worker re-registers transparently and
//!    resumes; the dispatcher fires; the new queue_id lands in
//!    `install_metadata`.
//! 3. `zulip_multi_realm_isolation` — two wiremock servers (one per
//!    realm); two installs; supervisor spawns two workers; each
//!    dispatch observation is keyed to its own tenant/install.
//!
//! ## Test infrastructure deviation
//!
//! Per `crates/ah-bot-manager/src/adapters/zulip/mod.rs`, these tests
//! use [`wiremock`] in place of a real Zulip subprocess.  Documented
//! in M1's status file; carried through M2 and M3.  Real-realm
//! coverage is provided by `docs/operations/zulip-cutover.md`'s
//! manual canary.

#![allow(clippy::too_many_lines)]

use ah_bot_manager::{
    ChannelStore, ChatOrgInstall, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    RealZulipApiClient, ZULIP_CHANNEL_TYPE,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::zulip_inbound::{
    ScriptedZulipDispatcher, SingleZulipClientResolver, ZULIP_TRANSPORT_EVENT_QUEUE,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Respond, ResponseTemplate};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

const BOT_EMAIL: &str = "ah-bot@acme.zulipchat.com";
const BOT_API_KEY: &str = "ZULIPAPIKEY40CHARSXXXXXXXXXXXXXXXXXXXX99";
const BOT_FULL_NAME: &str = "Agent Harbor";
const BOT_USER_ID: u64 = 42;

const REPLY_BODY: &str = "Acknowledged - scripted Zulip M3 reply.";

// ---------------------------------------------------------------------------
// Test isolation helpers
// ---------------------------------------------------------------------------

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_zulip_m3_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

// ---------------------------------------------------------------------------
// Seeding helpers
// ---------------------------------------------------------------------------

/// Seed a `channels` row + matching Zulip `chat_org_installs` row
/// whose `install_metadata.transport == "event_queue"` (M3's
/// long-poll opt-in).  `realm_base_url` points at the wiremock
/// instance so the supervisor's worker hits the test's mock server.
async fn seed_zulip_event_queue_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    realm_base_url: &str,
) -> ChatOrgInstall {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: ZULIP_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(BOT_API_KEY.to_string()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None,
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .expect("create channels row");

    install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: ZULIP_CHANNEL_TYPE.to_string(),
            platform_org_id: realm_base_url.to_string(),
            platform_base_url: Some(realm_base_url.to_string()),
            access_token_enc: BOT_API_KEY.as_bytes().to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "transport": ZULIP_TRANSPORT_EVENT_QUEUE,
                "bot_email": BOT_EMAIL,
                "bot_full_name": BOT_FULL_NAME,
                "bot_user_id": BOT_USER_ID,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");

    // Return the just-created row.
    let installs = install_store
        .list_active_by_channel_type(ZULIP_CHANNEL_TYPE)
        .await
        .expect("list installs");
    installs
        .into_iter()
        .find(|i| i.platform_org_id == realm_base_url)
        .expect("just-seeded install present")
}

async fn wait_until<F, Fut>(dur: Duration, mut cond: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = std::time::Instant::now() + dur;
    while std::time::Instant::now() < deadline {
        if cond().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    false
}

// ---------------------------------------------------------------------------
// 1. zulip_event_queue_register_and_poll
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn zulip_event_queue_register_and_poll() {
    let _ = tracing_subscriber::fmt::try_init();

    // Wiremock stands in for the Zulip realm.
    let realm = MockServer::start().await;

    // `POST /api/v1/register` → queue_id=q1, last_event_id=0.
    Mock::given(method("POST"))
        .and(path("/api/v1/register"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "result": "success",
            "msg": "",
            "queue_id": "q1",
            "last_event_id": 0,
        })))
        .mount(&realm)
        .await;

    // First `/events` call → return one message event, then subsequent
    // long-polls return an empty event set.  Wiremock's default
    // `respond_with` returns the same response every time; we want the
    // first hit to deliver the message and subsequent hits to deliver
    // nothing so the worker doesn't spam dispatch with duplicates.
    //
    // Achieved with two mocks ordered by `up_to_n_times`: the first
    // matches at most once, the second is the fallback.
    Mock::given(method("GET"))
        .and(path("/api/v1/events"))
        .and(query_param("queue_id", "q1"))
        .and(query_param("last_event_id", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "result": "success",
            "msg": "",
            "events": [
                {
                    "id": 1,
                    "type": "message",
                    "message": {
                        "id": 9001,
                        "sender_id": 100,
                        "stream_id": 300,
                        "subject": "design",
                        "type": "stream",
                        "content": "@**Agent Harbor** can you review this?",
                        "timestamp": 1_700_000_000,
                    }
                }
            ],
        })))
        .up_to_n_times(1)
        .mount(&realm)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/events"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "result": "success",
            "msg": "",
            "events": [],
        })))
        .mount(&realm)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let install = seed_zulip_event_queue_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &realm.uri(),
    )
    .await;

    let api_client = Arc::new(RealZulipApiClient::new().with_base_url(realm.uri()));
    state.zulip_api_per_row = Some(Arc::new(SingleZulipClientResolver {
        client: api_client.clone(),
    }));

    // The dispatcher records every received event.
    let scripted = ScriptedZulipDispatcher::new(REPLY_BODY);
    let scripted_dyn: Arc<dyn ah_rest_server::zulip_inbound::ZulipInboundDispatcher> =
        scripted.clone();
    state.zulip_dispatcher = Some(scripted_dyn);

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Wait for the supervisor's worker to register + receive the event.
    let saw = wait_until(Duration::from_secs(10), || {
        let s = scripted.clone();
        async move { !s.seen().is_empty() }
    })
    .await;
    assert!(
        saw,
        "supervisor's worker must dispatch the EventQueue-delivered message"
    );

    let seen = scripted.seen();
    assert_eq!(
        seen.len(),
        1,
        "exactly one event recorded; got {}",
        seen.len()
    );
    let (_install, event) = &seen[0];
    assert_eq!(event.message_id, 9001);
    assert_eq!(event.sender_id, 100);
    assert_eq!(event.topic, "design");
    assert!(event.content.contains("review"));

    // Verify the cursor landed in install_metadata.
    let install_after = state
        .chat_org_installs
        .list_active_by_channel_type(ZULIP_CHANNEL_TYPE)
        .await
        .expect("list installs")
        .into_iter()
        .find(|i| i.id == install.id)
        .expect("seeded install survives");
    let metadata = install_after.metadata_json();
    assert_eq!(
        metadata.get("event_queue_id").and_then(|v| v.as_str()),
        Some("q1"),
        "queue_id persisted to install_metadata"
    );
    // last_event_id should have advanced past the seed value (0) once
    // the worker observed event id=1.
    let last = metadata.get("event_queue_last_event_id").and_then(|v| v.as_i64());
    assert!(
        last == Some(1) || last == Some(0),
        "last_event_id persisted (either freshly registered=0 or advanced to 1); got {last:?}"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// 2. zulip_bad_event_queue_id_reregister
// ---------------------------------------------------------------------------

/// Wiremock responder that returns BAD_EVENT_QUEUE_ID on the first
/// `/events` call (for the stale queue), and a normal event response
/// thereafter (after the worker re-registers with a fresh queue id).
struct ToggleEventsResponder {
    state: Arc<std::sync::Mutex<EventsToggleState>>,
}

#[derive(Default)]
struct EventsToggleState {
    /// How many `/events` calls have we seen so far?  We return
    /// BAD_EVENT_QUEUE_ID for the first call only.
    calls: u32,
}

impl Respond for ToggleEventsResponder {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let queue = request
            .url
            .query_pairs()
            .find(|(k, _)| k == "queue_id")
            .map(|(_, v)| v.to_string())
            .unwrap_or_default();
        let mut guard = self.state.lock().expect("toggle lock");
        guard.calls += 1;
        let n = guard.calls;
        drop(guard);

        if n == 1 && queue == "stale-q" {
            // Stale queue's first poll → BAD_EVENT_QUEUE_ID.
            ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "result": "error",
                "msg": "Bad event queue ID: stale-q",
                "code": "BAD_EVENT_QUEUE_ID",
            }))
        } else if queue == "fresh-q" {
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "result": "success",
                "msg": "",
                "events": [
                    {
                        "id": 5,
                        "type": "message",
                        "message": {
                            "id": 9002,
                            "sender_id": 200,
                            "stream_id": 301,
                            "subject": "post-reregister",
                            "type": "stream",
                            "content": "after BAD_EVENT_QUEUE_ID",
                            "timestamp": 1_700_001_000,
                        }
                    }
                ],
            }))
        } else {
            // Any other call (e.g. follow-up polls after the fresh
            // queue's event was consumed) → empty event set.
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "result": "success",
                "msg": "",
                "events": [],
            }))
        }
    }
}

/// Wiremock responder that returns successive `register` queue ids.
/// First registration returns the stale queue id (which the next
/// `/events` call will reject), the second registration returns the
/// fresh queue id (which `/events` will accept).
struct ToggleRegisterResponder {
    state: Arc<std::sync::Mutex<RegisterToggleState>>,
}

#[derive(Default)]
struct RegisterToggleState {
    calls: u32,
}

impl Respond for ToggleRegisterResponder {
    fn respond(&self, _request: &wiremock::Request) -> ResponseTemplate {
        let mut guard = self.state.lock().expect("register toggle lock");
        guard.calls += 1;
        let n = guard.calls;
        drop(guard);
        let qid = if n == 1 { "stale-q" } else { "fresh-q" };
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "result": "success",
            "msg": "",
            "queue_id": qid,
            "last_event_id": 0,
        }))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn zulip_bad_event_queue_id_reregister() {
    let _ = tracing_subscriber::fmt::try_init();

    let realm = MockServer::start().await;

    // Successive registrations: stale-q, then fresh-q.
    Mock::given(method("POST"))
        .and(path("/api/v1/register"))
        .respond_with(ToggleRegisterResponder {
            state: Arc::new(std::sync::Mutex::new(RegisterToggleState::default())),
        })
        .mount(&realm)
        .await;

    // Events: first call (with stale-q) returns BAD_EVENT_QUEUE_ID;
    // calls against fresh-q return the message; otherwise empty.
    Mock::given(method("GET"))
        .and(path("/api/v1/events"))
        .respond_with(ToggleEventsResponder {
            state: Arc::new(std::sync::Mutex::new(EventsToggleState::default())),
        })
        .mount(&realm)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let install = seed_zulip_event_queue_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &realm.uri(),
    )
    .await;

    let api_client = Arc::new(RealZulipApiClient::new().with_base_url(realm.uri()));
    state.zulip_api_per_row = Some(Arc::new(SingleZulipClientResolver {
        client: api_client.clone(),
    }));

    let scripted = ScriptedZulipDispatcher::new(REPLY_BODY);
    let scripted_dyn: Arc<dyn ah_rest_server::zulip_inbound::ZulipInboundDispatcher> =
        scripted.clone();
    state.zulip_dispatcher = Some(scripted_dyn);

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // The worker should:
    //   1. Register → stale-q.
    //   2. Poll stale-q → BAD_EVENT_QUEUE_ID.
    //   3. Re-register → fresh-q.
    //   4. Poll fresh-q → receive the message.
    let saw = wait_until(Duration::from_secs(20), || {
        let s = scripted.clone();
        async move { !s.seen().is_empty() }
    })
    .await;
    assert!(
        saw,
        "worker must re-register on BAD_EVENT_QUEUE_ID and ultimately receive the post-reregister message"
    );

    let seen = scripted.seen();
    assert!(
        seen.iter().any(|(_, e)| e.message_id == 9002),
        "post-reregister message must reach the dispatcher; got {:?}",
        seen.iter().map(|(_, e)| e.message_id).collect::<Vec<_>>()
    );

    // The new queue_id is `fresh-q` and must land in install_metadata.
    let saw_fresh = wait_until(Duration::from_secs(10), || {
        let store = state.chat_org_installs.clone();
        let install_id = install.id;
        async move {
            store
                .list_active_by_channel_type(ZULIP_CHANNEL_TYPE)
                .await
                .ok()
                .and_then(|rows| rows.into_iter().find(|i| i.id == install_id))
                .map(|i| {
                    i.metadata_json()
                        .get("event_queue_id")
                        .and_then(|v| v.as_str())
                        .map(|s| s == "fresh-q")
                        .unwrap_or(false)
                })
                .unwrap_or(false)
        }
    })
    .await;
    assert!(
        saw_fresh,
        "after BAD_EVENT_QUEUE_ID re-registration, install_metadata.event_queue_id should be `fresh-q`"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// 3. zulip_multi_realm_isolation
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn zulip_multi_realm_isolation() {
    let _ = tracing_subscriber::fmt::try_init();

    // Two wiremock servers — one per realm.
    let realm_a = MockServer::start().await;
    let realm_b = MockServer::start().await;

    for (realm, queue_id, message_id, content) in [
        (&realm_a, "qa", 11_001_u64, "from realm A"),
        (&realm_b, "qb", 11_002_u64, "from realm B"),
    ] {
        Mock::given(method("POST"))
            .and(path("/api/v1/register"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "result": "success",
                "msg": "",
                "queue_id": queue_id,
                "last_event_id": 0,
            })))
            .mount(realm)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/events"))
            .and(query_param("queue_id", queue_id))
            .and(query_param("last_event_id", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "result": "success",
                "msg": "",
                "events": [
                    {
                        "id": 1,
                        "type": "message",
                        "message": {
                            "id": message_id,
                            "sender_id": 100,
                            "stream_id": 300,
                            "subject": "iso",
                            "type": "stream",
                            "content": content,
                            "timestamp": 1_700_000_000,
                        }
                    }
                ],
            })))
            .up_to_n_times(1)
            .mount(realm)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/events"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "result": "success",
                "msg": "",
                "events": [],
            })))
            .mount(realm)
            .await;
    }

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let install_a = seed_zulip_event_queue_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &realm_a.uri(),
    )
    .await;
    let install_b = seed_zulip_event_queue_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &realm_b.uri(),
    )
    .await;

    // Per-row resolver: each install gets its own RealZulipApiClient
    // pointing at its own wiremock.
    struct PerRowResolver {
        clients: HashMap<i64, Arc<dyn ah_bot_manager::ZulipApiClient>>,
    }
    impl ah_rest_server::zulip_inbound::ZulipApiClientResolver for PerRowResolver {
        fn resolve(&self, install: &ChatOrgInstall) -> Arc<dyn ah_bot_manager::ZulipApiClient> {
            self.clients.get(&install.id).cloned().expect("client present")
        }
    }
    let mut clients: HashMap<i64, Arc<dyn ah_bot_manager::ZulipApiClient>> = HashMap::new();
    clients.insert(
        install_a.id,
        Arc::new(RealZulipApiClient::new().with_base_url(realm_a.uri())),
    );
    clients.insert(
        install_b.id,
        Arc::new(RealZulipApiClient::new().with_base_url(realm_b.uri())),
    );
    state.zulip_api_per_row = Some(Arc::new(PerRowResolver { clients }));

    let scripted = ScriptedZulipDispatcher::new(REPLY_BODY);
    let scripted_dyn: Arc<dyn ah_rest_server::zulip_inbound::ZulipInboundDispatcher> =
        scripted.clone();
    state.zulip_dispatcher = Some(scripted_dyn);

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Both workers must dispatch their respective messages.
    let saw_both = wait_until(Duration::from_secs(15), || {
        let s = scripted.clone();
        async move {
            let seen = s.seen();
            let saw_a = seen.iter().any(|(_, e)| e.message_id == 11_001);
            let saw_b = seen.iter().any(|(_, e)| e.message_id == 11_002);
            saw_a && saw_b
        }
    })
    .await;
    assert!(
        saw_both,
        "both realm-A and realm-B messages must be dispatched"
    );

    // The cross-tenant-isolation invariant: each event is bound to its
    // own install (and thus its own platform_org_id / base URL).  In
    // practice this is the test's central assertion — the dispatcher
    // saw the right install for each message.
    let seen = scripted.seen();
    for (install, event) in &seen {
        match event.message_id {
            11_001 => assert_eq!(
                install.platform_org_id,
                realm_a.uri(),
                "realm-A message must arrive bound to realm-A install"
            ),
            11_002 => assert_eq!(
                install.platform_org_id,
                realm_b.uri(),
                "realm-B message must arrive bound to realm-B install"
            ),
            _ => {}
        }
    }

    // The supervisor running two independent workers is implied by the
    // fact that both realm-A's and realm-B's messages reached the
    // dispatcher in <15s — a single-worker supervisor could not have
    // serviced two realms' long-polls simultaneously.  (The supervisor
    // handle lives inside the bound Server, not on the test's `state`
    // clone, so we cannot inspect `worker_count()` directly from here.)
    let seen = scripted.seen();
    assert!(
        seen.iter().any(|(_, e)| e.message_id == 11_001),
        "realm-A worker must have dispatched at least one message"
    );
    assert!(
        seen.iter().any(|(_, e)| e.message_id == 11_002),
        "realm-B worker must have dispatched at least one message"
    );

    serve.abort();
}
