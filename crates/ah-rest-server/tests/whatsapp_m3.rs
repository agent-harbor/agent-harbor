// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp-Channel M3 integration tests.
//!
//! Two automated verification entries from
//! `specs/Public/WhatsApp-Channel.milestones.org`:
//!
//! 1. `whatsapp_rate_limit_pause_and_resume` — wiremock returns 429
//!    with `Retry-After: 2` on the first outbound POST; AH pauses the
//!    install + queues the next inbound; the sweeper drains the queue
//!    when the pause window expires; both deliveries land as
//!    successful outbound POSTs.
//! 2. `whatsapp_per_install_observability` — exercise inbound +
//!    outbound cycles + a forced template fallback + a 429; assert
//!    `GET /api/v1/chat/whatsapp/metrics?install_id=<id>` returns the
//!    expected per-install counters.
//!
//! Both tests use the M2 unique-temp-file SQLite fixture pattern
//! ([`fresh_db_path`]) — `:memory:` aliases across tests in the same
//! process via SQLite shared cache, which causes
//! `Manager(AuthFailure)` from the per-tenant DEK layer.

use ah_bot_manager::adapters::whatsapp::signature::{
    WHATSAPP_SIGNATURE_HEADER, compute_signature,
};
use ah_bot_manager::{
    CHAT_USER_BIND_SCOPE, ChannelStore, ChatOrgInstallStore, CreateChannelParams,
    CreateOrgInstallParams, RealWhatsAppApiClient, StartTokenClaims,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::whatsapp_inbound::{
    ProductionWhatsAppDispatcher, ScriptedWhatsAppDispatcher, SingleWhatsAppClientResolver,
    sweep_rate_limit_once,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const APP_SECRET: &str = "test-whatsapp-app-secret-m3";
const WEBHOOK_SECRET: &str = "wh-secret-whatsapp-m3";
const VERIFY_TOKEN: &str = "test-verify-token-m3";
const PHONE_NUMBER_ID: &str = "PNI_BOT_M3";
const BUSINESS_ACCOUNT_ID: &str = "300400500600700";
const ACCESS_TOKEN: &str = "EAA_M3_AccessToken";
const SENDER_PHONE: &str = "14155557777";
const REPLY_BODY: &str = "M3 scripted reply";
const DISPLAY_PHONE: &str = "+15558889999";

// ---------------------------------------------------------------------------
// Test fixture helpers
// ---------------------------------------------------------------------------

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_whatsapp_m3_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

/// Seed the M3 channel + install row.  The install metadata carries
/// the webhook URL secret, the App Secret used for HMAC verification,
/// and (when supplied) the pre-approved `agent_reply_template` name
/// the outside-window fallback uses.
async fn seed_whatsapp_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    agent_reply_template: Option<&str>,
) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: "whatsapp".to_string(),
                chat_id: None,
                token: Some(ACCESS_TOKEN.to_string()),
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

    let mut metadata = serde_json::json!({
        "webhook_secret": WEBHOOK_SECRET,
        "app_secret": APP_SECRET,
        "verify_token": VERIFY_TOKEN,
        "phone_number_id": PHONE_NUMBER_ID,
        "business_account_id": BUSINESS_ACCOUNT_ID,
        "display_phone_number": DISPLAY_PHONE,
        "send_unbound_hint": false,
    });
    if let Some(tpl) = agent_reply_template {
        metadata
            .as_object_mut()
            .unwrap()
            .insert(
                "agent_reply_template".to_string(),
                serde_json::Value::String(tpl.to_string()),
            );
        metadata.as_object_mut().unwrap().insert(
            "agent_reply_template_language".to_string(),
            serde_json::Value::String("en_US".to_string()),
        );
    }

    install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: "whatsapp".to_string(),
            platform_org_id: PHONE_NUMBER_ID.to_string(),
            platform_base_url: None,
            access_token_enc: ACCESS_TOKEN.as_bytes().to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(metadata),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

fn sign_for_test(body: &[u8]) -> String {
    compute_signature(APP_SECRET.as_bytes(), body)
}

fn text_message_envelope(
    wamid: &str,
    body: &str,
    sender: &str,
    ts: i64,
) -> serde_json::Value {
    serde_json::json!({
        "object": "whatsapp_business_account",
        "entry": [{
            "id": BUSINESS_ACCOUNT_ID,
            "changes": [{
                "value": {
                    "messaging_product": "whatsapp",
                    "metadata": {
                        "phone_number_id": PHONE_NUMBER_ID,
                        "display_phone_number": DISPLAY_PHONE,
                    },
                    "contacts": [{
                        "profile": {"name": "Alice"},
                        "wa_id": sender,
                    }],
                    "messages": [{
                        "from": sender,
                        "id": wamid,
                        "timestamp": ts.to_string(),
                        "type": "text",
                        "text": {"body": body},
                    }],
                },
                "field": "messages",
            }],
        }],
    })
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

/// Pre-bind the M3 sender so the dispatcher routes inbounds through
/// the inner agent path rather than the unbound/sender-allowlist
/// branch.
async fn prebind_sender(state: &ah_rest_server::state::AppState) {
    state
        .chat_bindings
        .upsert(
            "whatsapp",
            SENDER_PHONE,
            SENDER_PHONE,
            DEFAULT_TENANT_ID,
            "user-alice-m3",
        )
        .await
        .expect("pre-bind sender");
}

/// Wire the M3 production dispatcher onto `state`, sharing the rate-
/// limit + metrics handles already living on the state.
fn install_dispatcher(state: &mut ah_rest_server::state::AppState) {
    let inner = ScriptedWhatsAppDispatcher::new(REPLY_BODY);
    let production = ProductionWhatsAppDispatcher::new(
        inner.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone(),
        state.chat_bindings.clone(),
        state.chat_org_installs.clone(),
        state.whatsapp_session_tracker.clone(),
    )
    .with_rate_limit(state.whatsapp_rate_limit.clone())
    .with_metrics(state.whatsapp_metrics.clone());
    state.whatsapp_dispatcher = Some(production);
}

// ---------------------------------------------------------------------------
// 1. whatsapp_rate_limit_pause_and_resume
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn whatsapp_rate_limit_pause_and_resume() {
    let _ = tracing_subscriber::fmt::try_init();

    // wiremock stand-in for graph.facebook.com.  First POST → 429 with
    // Retry-After: 2; subsequent POSTs → 200.  wiremock matches in
    // mount order, so the priority-1 stub (the 429) is registered
    // FIRST and consumed by the first call only.
    let cloud_api = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/{PHONE_NUMBER_ID}/messages")))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "2")
                .set_body_json(serde_json::json!({
                    "error": {
                        "message": "Application request limit reached",
                        "code": 80007,
                    }
                })),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&cloud_api)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/{PHONE_NUMBER_ID}/messages")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "messaging_product": "whatsapp",
            "contacts": [{"input": SENDER_PHONE, "wa_id": SENDER_PHONE}],
            "messages": [{"id": "wamid.OUT_RL_M3"}],
        })))
        .with_priority(2)
        .mount(&cloud_api)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state = DefaultServerDependencies::new(config.clone())
        .await
        .expect("deps")
        .into_state();

    seed_whatsapp_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        None,
    )
    .await;

    let api_client = Arc::new(RealWhatsAppApiClient::new().with_base_url(cloud_api.uri()));
    state.whatsapp_api_per_row = Some(Arc::new(SingleWhatsAppClientResolver {
        client: api_client.clone(),
    }));

    prebind_sender(&state).await;
    // Warm the session window so the dispatcher's outbound goes as
    // free-form text (no template configured).
    let now = chrono::Utc::now().timestamp();
    state
        .whatsapp_session_tracker
        .record_inbound(SENDER_PHONE, now);

    install_dispatcher(&mut state);

    let server = Server::with_state(config, state.clone())
        .await
        .expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Lookup the install id so we can poll the rate-limit state.
    let installs = state
        .chat_org_installs
        .list_active_for_tenant("whatsapp", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(installs.len(), 1);
    let install_id = installs[0].id;

    let http = reqwest::Client::new();
    let url = format!("http://{addr}/api/v1/chat/whatsapp/webhook/{WEBHOOK_SECRET}");

    // --- First delivery: dispatcher trips the 429; install paused;
    //     delivery queued; webhook returns 200. ---
    let envelope1 = text_message_envelope(
        "wamid.RL_M3_001",
        "hello agent",
        SENDER_PHONE,
        now,
    );
    let body1 = serde_json::to_vec(&envelope1).expect("serialize 1");
    let sig1 = sign_for_test(&body1);
    let resp1 = http
        .post(&url)
        .header(WHATSAPP_SIGNATURE_HEADER, &sig1)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body1)
        .send()
        .await
        .expect("post 1");
    assert_eq!(
        resp1.status().as_u16(),
        200,
        "first delivery 200s even though dispatch hit 429"
    );

    // Poll for the pause record.
    let pause_state = state.whatsapp_rate_limit.clone();
    let paused = wait_until(Duration::from_secs(5), || {
        let ps = pause_state.clone();
        async move { ps.paused_until_value(install_id).is_some() }
    })
    .await;
    assert!(paused, "install paused after the 429");

    // --- Second delivery: handler observes the pause; queues; 200. ---
    let envelope2 = text_message_envelope(
        "wamid.RL_M3_002",
        "follow-up while paused",
        SENDER_PHONE,
        now + 1,
    );
    let body2 = serde_json::to_vec(&envelope2).expect("serialize 2");
    let sig2 = sign_for_test(&body2);
    let resp2 = http
        .post(&url)
        .header(WHATSAPP_SIGNATURE_HEADER, &sig2)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body2)
        .send()
        .await
        .expect("post 2");
    assert_eq!(
        resp2.status().as_u16(),
        200,
        "second delivery 200s and is queued while install is paused"
    );
    // The first delivery was queued by the webhook handler's catch
    // branch (after the dispatcher returned RateLimited).  The second
    // delivery was queued by the handler's pre-dispatch `is_paused`
    // check.  Both should be in the queue.
    assert_eq!(
        pause_state.queue_len(install_id),
        2,
        "both deliveries queued (first via catch-branch, second via pre-dispatch is_paused)"
    );

    // Inspect wiremock's outbound counter: exactly one POST so far
    // (the 429 response).
    let recorded_before = cloud_api.received_requests().await.unwrap_or_default();
    assert_eq!(
        recorded_before.len(),
        1,
        "exactly one outbound POST so far (the 429)"
    );

    // --- Wait for the pause window to expire (~2 s). ---
    tokio::time::sleep(Duration::from_millis(2500)).await;

    // Drive a deterministic sweeper tick — the background task also
    // runs every 5 s but we don't want to wait that long.
    sweep_rate_limit_once(&state).await;

    // After the sweeper drains, BOTH queued deliveries get
    // re-dispatched.  Combined with the original 429 POST, that's
    // three total POSTs landing in wiremock.
    let cloud_api_ref = &cloud_api;
    let ok = wait_until(Duration::from_secs(8), || async move {
        cloud_api_ref
            .received_requests()
            .await
            .unwrap_or_default()
            .len()
            >= 3
    })
    .await;
    assert!(
        ok,
        "both queued deliveries re-dispatched after pause expiry"
    );

    let recorded = cloud_api.received_requests().await.unwrap_or_default();
    assert_eq!(
        recorded.len(),
        3,
        "three POSTs total: original 429-receiving + two queued-then-drained"
    );
    assert_eq!(
        pause_state.queue_len(install_id),
        0,
        "pause queue drained"
    );
    assert!(
        pause_state.paused_until_value(install_id).is_none(),
        "pause record cleared"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// 2. whatsapp_per_install_observability
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn whatsapp_per_install_observability() {
    let _ = tracing_subscriber::fmt::try_init();

    // wiremock: first 6 POSTs (3 inbound replies + 1 forced template
    // fallback + 2 wiremock-budget headroom) succeed; then one POST
    // returns 429 with Retry-After: 2 to drive the rate_limit_hits
    // counter.  Subsequent POSTs succeed again so the sweeper has a
    // happy retry path.
    let cloud_api = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/{PHONE_NUMBER_ID}/messages")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "messaging_product": "whatsapp",
            "contacts": [{"input": SENDER_PHONE, "wa_id": SENDER_PHONE}],
            "messages": [{"id": "wamid.OUT_OBS_M3"}],
        })))
        .up_to_n_times(4)
        .with_priority(1)
        .mount(&cloud_api)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/{PHONE_NUMBER_ID}/messages")))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "2")
                .set_body_json(serde_json::json!({
                    "error": {
                        "message": "Application request limit reached",
                        "code": 80007,
                    }
                })),
        )
        .up_to_n_times(1)
        .with_priority(2)
        .mount(&cloud_api)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/{PHONE_NUMBER_ID}/messages")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "messaging_product": "whatsapp",
            "contacts": [{"input": SENDER_PHONE, "wa_id": SENDER_PHONE}],
            "messages": [{"id": "wamid.OUT_OBS_M3_AFTER"}],
        })))
        .with_priority(3)
        .mount(&cloud_api)
        .await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state = DefaultServerDependencies::new(config.clone())
        .await
        .expect("deps")
        .into_state();

    seed_whatsapp_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        Some("agent_reply_template"),
    )
    .await;

    let api_client = Arc::new(RealWhatsAppApiClient::new().with_base_url(cloud_api.uri()));
    state.whatsapp_api_per_row = Some(Arc::new(SingleWhatsAppClientResolver {
        client: api_client.clone(),
    }));

    prebind_sender(&state).await;
    install_dispatcher(&mut state);

    let server = Server::with_state(config, state.clone())
        .await
        .expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let installs = state
        .chat_org_installs
        .list_active_for_tenant("whatsapp", DEFAULT_TENANT_ID)
        .await
        .expect("list installs");
    assert_eq!(installs.len(), 1);
    let install_id = installs[0].id;

    let http = reqwest::Client::new();
    let metrics_url = format!(
        "http://{addr}/api/v1/chat/whatsapp/metrics?install_id={install_id}"
    );
    let webhook_url =
        format!("http://{addr}/api/v1/chat/whatsapp/webhook/{WEBHOOK_SECRET}");

    // --- 3 inbound + 3 corresponding outbound within session window. ---
    let now = chrono::Utc::now().timestamp();
    for i in 0..3 {
        let envelope = text_message_envelope(
            &format!("wamid.OBS_M3_INBOUND_{i}"),
            &format!("hello {i}"),
            SENDER_PHONE,
            now + i as i64,
        );
        let body = serde_json::to_vec(&envelope).expect("serialize");
        let sig = sign_for_test(&body);
        let resp = http
            .post(&webhook_url)
            .header(WHATSAPP_SIGNATURE_HEADER, &sig)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .expect("post");
        assert_eq!(resp.status().as_u16(), 200);
    }

    // Wait until 3 outbound POSTs land in wiremock.
    let ok = wait_until(Duration::from_secs(10), || {
        let mock = &cloud_api;
        async move {
            mock.received_requests().await.unwrap_or_default().len() >= 3
        }
    })
    .await;
    assert!(ok, "3 outbound replies recorded by wiremock");

    let resp = http.get(&metrics_url).send().await.expect("metrics 1");
    assert_eq!(resp.status().as_u16(), 200);
    let body: serde_json::Value = resp.json().await.expect("metrics json");
    assert_eq!(
        body.get("session_messages_sent").and_then(|v| v.as_u64()),
        Some(3),
        "3 session messages recorded; body={body}"
    );
    assert_eq!(
        body.get("template_messages_sent").and_then(|v| v.as_u64()),
        Some(0),
        "no template messages yet; body={body}"
    );
    assert_eq!(
        body.get("rate_limit_hits").and_then(|v| v.as_u64()),
        Some(0),
        "no rate-limit hits yet; body={body}"
    );

    // --- Force an out-of-window outbound to bump template_messages_sent. ---
    //
    // The session tracker takes max() — once the in-session
    // inbounds bumped SENDER_PHONE to `now`, sending another inbound
    // with a stale timestamp would NOT push the tracker back.  So we
    // use a DIFFERENT phone whose only inbound carries a 25h-old
    // timestamp; the dispatcher's outbound path then falls back to
    // the configured `agent_reply_template`.
    const SENDER_PHONE_STALE: &str = "14155558888";
    state
        .chat_bindings
        .upsert(
            "whatsapp",
            SENDER_PHONE_STALE,
            SENDER_PHONE_STALE,
            DEFAULT_TENANT_ID,
            "user-bob-m3",
        )
        .await
        .expect("pre-bind stale sender");
    let stale = now - 25 * 3600;
    let envelope_stale = text_message_envelope(
        "wamid.OBS_M3_STALE",
        "hello after 25h",
        SENDER_PHONE_STALE,
        stale,
    );
    let body = serde_json::to_vec(&envelope_stale).expect("serialize");
    let sig = sign_for_test(&body);
    let resp = http
        .post(&webhook_url)
        .header(WHATSAPP_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .expect("post stale");
    assert_eq!(resp.status().as_u16(), 200);

    let ok = wait_until(Duration::from_secs(10), || {
        let mock = &cloud_api;
        async move {
            // Look for a template-typed POST in the recorded bodies.
            let recorded = mock.received_requests().await.unwrap_or_default();
            recorded.iter().any(|r| {
                serde_json::from_slice::<serde_json::Value>(&r.body)
                    .ok()
                    .and_then(|v| {
                        v.get("type").and_then(|t| t.as_str()).map(|s| s == "template")
                    })
                    .unwrap_or(false)
            })
        }
    })
    .await;
    assert!(ok, "template fallback outbound recorded");

    let resp = http.get(&metrics_url).send().await.expect("metrics 2");
    let body: serde_json::Value = resp.json().await.expect("metrics json 2");
    assert_eq!(
        body.get("template_messages_sent").and_then(|v| v.as_u64()),
        Some(1),
        "exactly one template message recorded; body={body}"
    );
    // Session count unchanged.
    assert_eq!(
        body.get("session_messages_sent").and_then(|v| v.as_u64()),
        Some(3),
        "session count unchanged; body={body}"
    );

    // --- Force a 429 to bump rate_limit_hits. ---
    //
    // The wiremock stub matrix returns 429 on the NEXT POST.  Send
    // another in-window inbound (we just sent a stale-timestamp
    // inbound; bump the session window first so the dispatcher tries
    // the free-form text path which is what the wiremock 429 stub
    // matches).
    state
        .whatsapp_session_tracker
        .record_inbound(SENDER_PHONE, chrono::Utc::now().timestamp());

    let envelope_429 = text_message_envelope(
        "wamid.OBS_M3_429",
        "trigger 429",
        SENDER_PHONE,
        chrono::Utc::now().timestamp(),
    );
    let body = serde_json::to_vec(&envelope_429).expect("serialize");
    let sig = sign_for_test(&body);
    let resp = http
        .post(&webhook_url)
        .header(WHATSAPP_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .expect("post 429");
    assert_eq!(resp.status().as_u16(), 200);

    let metrics_handle = state.whatsapp_metrics.clone();
    let ok = wait_until(Duration::from_secs(10), || {
        let m = metrics_handle.clone();
        async move {
            let (_, _, rl) = m.snapshot(install_id);
            rl >= 1
        }
    })
    .await;
    assert!(ok, "rate_limit_hits >= 1 after forced 429");

    let resp = http.get(&metrics_url).send().await.expect("metrics 3");
    let body: serde_json::Value = resp.json().await.expect("metrics json 3");
    assert!(
        body.get("rate_limit_hits").and_then(|v| v.as_u64()).unwrap_or(0) >= 1,
        "rate_limit_hits incremented; body={body}"
    );

    serve.abort();

    // Silence unused-warning for the unused but documentation-relevant
    // import.
    let _ = (CHAT_USER_BIND_SCOPE, std::marker::PhantomData::<StartTokenClaims>);
}
