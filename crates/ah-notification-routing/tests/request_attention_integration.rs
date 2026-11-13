// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end integration test for the [`request_human_attention`]
//! bridge against the real [`BasicNotificationRouter`] + sqlite-backed
//! [`NotificationStore`].
//!
//! Covers the wire shape the JS API expects:
//!   1. Call `request_human_attention` with `expect_response = false`
//!      and a valid recipient.
//!   2. Verify the notification lands in the inbox via
//!      `store.list_notifications` with the correct kind, source kind
//!      (`automation`), source ref (= `session_id`), urgency, and
//!      `payload.extras.visual_handoff_url` / `attention_kind` keys.
//!   3. Verify the publish + state-machine walk leaves the notification
//!      in [`NotificationState::Completed`] for the fire-and-forget
//!      path (the built-in catch-all WebUI inbox sink handles it).
//!
//! Also covers the timeout path against the real router:
//!   4. Call `request_human_attention` with `expect_response = true`
//!      and `expires_in_secs = 1`; no responder is wired, so the
//!      router's internal timeout fires within a couple seconds and
//!      the bridge surfaces [`RouterError::Timeout`].

use ah_notification_routing::{
    AttentionKind, BasicNotificationRouter, ContentFormat, ListNotificationsFilters,
    NewNotification, NotificationRecipient, NotificationSource, NotificationState,
    NotificationStore, RequestHumanAttentionOpts, RouterError, SinkRegistry, Urgency,
    WebUiInboxSink, request_human_attention,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::str::FromStr;
use std::sync::Arc;
use tempfile::TempDir;

/// Build a fresh router backed by a per-test sqlite tempfile (NOT
/// `:memory:` — the spec forbids it and the WhatsApp M2 work hit the
/// shared-cache aliasing bug).  Returns the router + the store +
/// the tempdir handle so the test can keep the file alive for the
/// duration of the test.
async fn fresh_router_with_webui_inbox()
-> (BasicNotificationRouter, Arc<NotificationStore>, TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("nr.sqlite");
    let url = format!("sqlite:{}", path.display());
    let options = SqliteConnectOptions::from_str(&url).expect("parse url").create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .expect("pool");
    let store = Arc::new(NotificationStore::new(pool));
    store.run_migrations().await.expect("migrate");
    let registry = SinkRegistry::new();
    registry.register(Arc::new(WebUiInboxSink::new(store.clone())));
    let router = BasicNotificationRouter::new(store.clone(), registry, "tenant-A".to_string());
    (router, store, tmp)
}

fn sample_opts() -> RequestHumanAttentionOpts {
    RequestHumanAttentionOpts {
        session_id: "ah-browser:integration".to_string(),
        script: "tests/login.js".to_string(),
        kind: AttentionKind::TwoFactor,
        title: "Enter the 2FA code".to_string(),
        body: Some("Sent to +1-555-…".to_string()),
        body_format: ContentFormat::Markdown,
        urgency: Urgency::High,
        expect_response: false,
        response_schema: None,
        expires_in_secs: None,
        visual_handoff_url: Some("https://host.example/screencast/integ".to_string()),
    }
}

#[tokio::test]
async fn fire_and_forget_publish_lands_in_inbox_with_correct_shape() {
    let (router, store, _tmp) = fresh_router_with_webui_inbox().await;
    let recipient = NotificationRecipient::User("user-1".to_string());

    let out = request_human_attention(
        &router,
        recipient.clone(),
        "tenant-A".to_string(),
        sample_opts(),
        None,
    )
    .await
    .expect("request_human_attention");
    assert_eq!(out, None, "fire-and-forget returns Ok(None)");

    // Verify the notification is present in the inbox with the right
    // shape.  The built-in catch-all route routes through the WebUI
    // inbox sink (the only one registered), so we expect exactly one
    // notification.
    let rows = store
        .list_notifications("tenant-A", &recipient, &ListNotificationsFilters::default())
        .await
        .expect("list_notifications");
    assert_eq!(rows.len(), 1, "exactly one notification in the inbox");
    let n = &rows[0];

    // Kind / urgency / source.
    assert_eq!(
        n.kind,
        ah_notification_routing::NotificationKind::AutomationTwoFactor,
    );
    assert_eq!(n.urgency, Urgency::High);
    match &n.source {
        // The store only round-trips the source discriminator + ref
        // (the `script` field of the bridge's input is not yet
        // persisted to its own column — A.2 store landed before M11
        // and its `source_from_db` reconstructs `Automation` with the
        // session_id from `source_ref` and an empty `script`).  M11's
        // bridge feeds the script into the publish body so once the
        // store grows a column for it, this assertion can tighten;
        // until then, verify only what the store guarantees.
        NotificationSource::Automation { session_id, .. } => {
            assert_eq!(session_id, "ah-browser:integration");
        }
        other => panic!("expected Automation source, got {other:?}"),
    }
    assert_eq!(n.source.kind_str(), "automation");
    assert_eq!(
        n.source.ref_str().as_deref(),
        Some("ah-browser:integration"),
    );

    // Payload extras carry the visual_handoff_url + attention_kind.
    let url = n
        .payload
        .extras
        .get("visual_handoff_url")
        .and_then(|v| v.as_str())
        .expect("visual_handoff_url");
    assert_eq!(url, "https://host.example/screencast/integ");
    let kind = n
        .payload
        .extras
        .get("attention_kind")
        .and_then(|v| v.as_str())
        .expect("attention_kind");
    assert_eq!(kind, "two_factor");

    // After fire-and-forget through the WebUI inbox the parent is
    // Completed (no expect_response, so the publish state-machine
    // walks straight through Delivering → Completed).
    assert_eq!(n.state, NotificationState::Completed);
}

#[tokio::test]
async fn request_with_expect_response_times_out_against_real_router() {
    let (router, _store, _tmp) = fresh_router_with_webui_inbox().await;
    let recipient = NotificationRecipient::User("user-1".to_string());
    let mut opts = sample_opts();
    opts.expect_response = true;
    // Keep the window tight so the test doesn't hang on a regression
    // (the real router bounds the wait via the notification's
    // `expires_at` rather than an outer `tokio::time::timeout` so we
    // can't pause-the-clock our way around it).
    opts.expires_in_secs = Some(1);

    let err = request_human_attention(&router, recipient, "tenant-A".to_string(), opts, None)
        .await
        .expect_err("no responder → timeout");
    assert!(
        matches!(err, RouterError::Timeout(_)),
        "expected RouterError::Timeout, got {err:?}",
    );
}

#[tokio::test]
async fn request_with_ampa_intent_collapses_to_automation_attention_kind() {
    let (router, store, _tmp) = fresh_router_with_webui_inbox().await;
    let recipient = NotificationRecipient::User("user-2".to_string());
    let mut opts = sample_opts();
    opts.kind = AttentionKind::AccountFlagged;
    opts.session_id = "ampa:install-1".to_string();
    opts.script = "ampa-twitter-adapter".to_string();
    opts.visual_handoff_url = None;
    let _ = request_human_attention(
        &router,
        recipient.clone(),
        "tenant-A".to_string(),
        opts,
        None,
    )
    .await
    .expect("request_human_attention");
    let rows = store
        .list_notifications("tenant-A", &recipient, &ListNotificationsFilters::default())
        .await
        .expect("list_notifications");
    assert_eq!(rows.len(), 1);
    // The router-level kind collapses, but the extras retain the
    // original discriminator so downstream UIs can re-discriminate.
    assert_eq!(
        rows[0].kind,
        ah_notification_routing::NotificationKind::AutomationAttention,
    );
    let kind = rows[0]
        .payload
        .extras
        .get("attention_kind")
        .and_then(|v| v.as_str())
        .expect("attention_kind");
    assert_eq!(kind, "account_flagged");
    // No visual_handoff_url when none was provided.
    assert!(rows[0].payload.extras.get("visual_handoff_url").is_none());
}

/// Touch the [`NewNotification`] re-export so the integration crate
/// keeps the public surface contract.  If a refactor removes the
/// re-export this test stops compiling, prompting a deliberate fix.
#[test]
fn public_api_re_exports_compile() {
    fn _assert_send<T: Send>() {}
    _assert_send::<NewNotification>();
    _assert_send::<RouterError>();
}

// ---------------------------------------------------------------------------
// `request_human_attention_via_store`: a host sharing the store with the
// process that serves `/respond` (AQ6, `ah browser` handoffs).
// ---------------------------------------------------------------------------

/// A second, independent handle on the same database file — what the daemon
/// serving `/respond` holds while `ah browser` holds the first.
async fn second_handle(tmp: &TempDir) -> Arc<NotificationStore> {
    let url = format!("sqlite:{}", tmp.path().join("nr.sqlite").display());
    Arc::new(NotificationStore::open_at_url(&url).await.expect("second handle"))
}

#[derive(Default)]
struct CountingTtl {
    pauses: std::sync::atomic::AtomicUsize,
    resumes: std::sync::atomic::AtomicUsize,
}

impl ah_notification_routing::SessionTtlGuard for CountingTtl {
    fn pause_idle_reaper(&self) {
        self.pauses.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    fn resume_idle_reaper(&self) {
        self.resumes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn handoff_opts(expires_in_secs: Option<u32>) -> RequestHumanAttentionOpts {
    RequestHumanAttentionOpts {
        kind: AttentionKind::Captcha,
        title: "Solve the challenge".to_string(),
        expect_response: false,
        expires_in_secs,
        ..sample_opts()
    }
}

#[tokio::test]
async fn via_store_resolves_with_a_response_recorded_by_another_handle() {
    let (router, _store, tmp) = fresh_router_with_webui_inbox().await;
    let daemon = second_handle(&tmp).await;
    let ttl = CountingTtl::default();
    let recipient = NotificationRecipient::User("user-1".to_string());
    let (id_tx, id_rx) = tokio::sync::oneshot::channel();

    let responder = {
        let daemon = daemon.clone();
        tokio::spawn(async move {
            let id: uuid::Uuid = id_rx.await.expect("published id");
            ah_notification_routing::record_response(
                &daemon,
                &SinkRegistry::new(),
                "tenant-A",
                id,
                ah_notification_routing::ResponsePayload::Selection {
                    choice_id: "done".to_string(),
                },
                None,
            )
            .await
            .expect("record response")
            .expect("open notification");
            id
        })
    };

    let resolved = ah_notification_routing::request_human_attention_via_store(
        &router,
        recipient,
        handoff_opts(Some(30)),
        Some(&ttl),
        std::time::Duration::from_millis(20),
        move |notification| {
            let _ = id_tx.send(notification.id);
        },
    )
    .await
    .expect("resolved");
    let id = responder.await.expect("responder");
    assert_eq!(resolved.notification.id, id);
    assert_eq!(
        resolved.response,
        ah_notification_routing::ResponsePayload::Selection {
            choice_id: "done".to_string()
        }
    );
    // Published as response-required even though the script wants no payload.
    assert!(resolved.notification.expect_response);
    assert_eq!(
        resolved.notification.payload.extras["visual_handoff_url"],
        "https://host.example/screencast/integ"
    );
    assert_eq!(ttl.pauses.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(ttl.resumes.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn via_store_times_out_and_expires_the_row() {
    let (router, store, _tmp) = fresh_router_with_webui_inbox().await;
    let ttl = CountingTtl::default();
    let (id_tx, id_rx) = std::sync::mpsc::channel();
    let started = std::time::Instant::now();
    let err = ah_notification_routing::request_human_attention_via_store(
        &router,
        NotificationRecipient::User("user-1".to_string()),
        handoff_opts(Some(1)),
        Some(&ttl),
        std::time::Duration::from_millis(20),
        move |notification| {
            let _ = id_tx.send(notification.id);
        },
    )
    .await
    .expect_err("no response");
    assert!(matches!(err, RouterError::Timeout(_)), "got {err:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let id = id_rx.recv().expect("published");
    let row = store.get_notification("tenant-A", id).await.unwrap().unwrap();
    assert_eq!(row.state, NotificationState::Expired);
    assert_eq!(ttl.resumes.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn via_store_reports_a_retracted_request_as_cancelled() {
    let (router, _store, tmp) = fresh_router_with_webui_inbox().await;
    let daemon = second_handle(&tmp).await;
    let (id_tx, id_rx) = tokio::sync::oneshot::channel();
    let retractor = tokio::spawn(async move {
        let id: uuid::Uuid = id_rx.await.expect("published id");
        assert!(daemon.retract_if_open("tenant-A", id).await.expect("retract"));
        // A second retraction, or a late expiry, leaves the row alone.
        assert!(!daemon.retract_if_open("tenant-A", id).await.expect("retract"));
        assert!(!daemon.expire_if_open("tenant-A", id).await.expect("expire"));
    });
    let err = ah_notification_routing::request_human_attention_via_store(
        &router,
        NotificationRecipient::User("user-1".to_string()),
        handoff_opts(Some(30)),
        None,
        std::time::Duration::from_millis(20),
        move |notification| {
            let _ = id_tx.send(notification.id);
        },
    )
    .await
    .expect_err("retracted");
    retractor.await.expect("retractor");
    assert!(
        matches!(&err, RouterError::Cancelled(reason) if reason == "retracted"),
        "got {err:?}"
    );
}

#[tokio::test]
async fn set_payload_extra_annotates_a_completed_notification() {
    let (router, store, _tmp) = fresh_router_with_webui_inbox().await;
    let recipient = NotificationRecipient::User("user-1".to_string());
    request_human_attention(
        &router,
        recipient.clone(),
        "tenant-A".to_string(),
        sample_opts(),
        None,
    )
    .await
    .expect("publish");
    let rows = store
        .list_notifications("tenant-A", &recipient, &ListNotificationsFilters::default())
        .await
        .unwrap();
    let id = rows[0].id;
    assert_eq!(rows[0].state, NotificationState::Completed);
    store
        .set_payload_extra(
            "tenant-A",
            id,
            "handoff",
            serde_json::json!({ "completed": true }),
        )
        .await
        .expect("annotate");
    store
        .set_payload_extra("tenant-A", id, "other", serde_json::json!(1))
        .await
        .expect("annotate");
    let row = store.get_notification("tenant-A", id).await.unwrap().unwrap();
    assert_eq!(row.payload.extras["handoff"]["completed"], true);
    assert_eq!(row.payload.extras["other"], 1);
    // The keys the bridge wrote are kept.
    assert_eq!(row.payload.extras["attention_kind"], "two_factor");
    assert_eq!(row.payload.title, "Enter the 2FA code");
    let missing = store
        .set_payload_extra("tenant-A", uuid::Uuid::now_v7(), "k", serde_json::json!(1))
        .await;
    assert!(missing.is_err(), "an unknown notification is an error");
}

/// A requester that stops waiting withdraws its request with
/// `retract_open_notification`: the parent is `Retracted`, the inbox
/// delivery is superseded, and an answer that arrives afterwards (the person
/// answering a request whose run already ended) is refused — the REST
/// handler's 409 — instead of turning the withdrawn request `Completed`.
#[tokio::test]
async fn a_withdrawn_request_refuses_a_late_answer() {
    let (router, store, tmp) = fresh_router_with_webui_inbox().await;
    let daemon = second_handle(&tmp).await;
    let (id_tx, id_rx) = tokio::sync::oneshot::channel();
    let waiter = ah_notification_routing::request_human_attention_via_store(
        &router,
        NotificationRecipient::User("user-1".to_string()),
        handoff_opts(Some(60)),
        None,
        std::time::Duration::from_millis(20),
        move |notification| {
            let _ = id_tx.send(notification.id);
        },
    );
    let withdraw = async {
        let id: uuid::Uuid = id_rx.await.expect("published id");
        let registry = SinkRegistry::new();
        registry.register(Arc::new(WebUiInboxSink::new(store.clone())));
        assert!(
            ah_notification_routing::retract_open_notification(&store, &registry, "tenant-A", id)
                .await
                .expect("withdraw")
        );
        // Withdrawing twice is a no-op.
        assert!(
            !ah_notification_routing::retract_open_notification(&store, &registry, "tenant-A", id)
                .await
                .expect("withdraw again")
        );
        id
    };
    let (waited, id) = tokio::join!(waiter, withdraw);
    assert!(
        matches!(&waited, Err(RouterError::Cancelled(reason)) if reason == "retracted"),
        "got {waited:?}"
    );
    let deliveries = store.list_deliveries(id).await.expect("deliveries");
    assert!(!deliveries.is_empty());
    assert!(
        deliveries
            .iter()
            .all(|d| d.state == ah_notification_routing::DeliveryState::Superseded),
        "{deliveries:?}"
    );
    let late = ah_notification_routing::record_response(
        &daemon,
        &SinkRegistry::new(),
        "tenant-A",
        id,
        ah_notification_routing::ResponsePayload::Acknowledge,
        None,
    )
    .await
    .expect("record_response");
    assert!(late.is_none(), "a late answer must be refused");
    let row = daemon.get_notification("tenant-A", id).await.unwrap().unwrap();
    assert_eq!(row.state, NotificationState::Retracted);
}
