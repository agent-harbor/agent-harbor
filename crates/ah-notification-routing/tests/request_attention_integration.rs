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
        answer_by_person: false,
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

// ---------------------------------------------------------------------------
// Requests only the person answers (a browser handoff; `person_answer`)
// ---------------------------------------------------------------------------

const VIEW_URL: &str = "http://127.0.0.1:41234/handoff/00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

fn person_opts() -> RequestHumanAttentionOpts {
    RequestHumanAttentionOpts {
        visual_handoff_url: Some(VIEW_URL.to_string()),
        answer_by_person: true,
        ..handoff_opts(Some(30))
    }
}

/// An ordinary answer (`record_response`, what the daemon's `/respond`
/// without a person's credential and any other in-process caller use) is
/// refused and leaves the request open; the person's answer
/// (`record_person_answer`) completes it, carries a proof bound to the view
/// URL, and the waiter's own copy of the URL verifies it.
#[tokio::test]
async fn a_person_answered_request_refuses_an_ordinary_answer() {
    let (router, store, tmp) = fresh_router_with_webui_inbox().await;
    let daemon = second_handle(&tmp).await;
    let (id_tx, id_rx) = tokio::sync::oneshot::channel();
    let answers = {
        let daemon = daemon.clone();
        tokio::spawn(async move {
            let id: uuid::Uuid = id_rx.await.expect("published id");
            let refused = ah_notification_routing::record_response(
                &daemon,
                &SinkRegistry::new(),
                "tenant-A",
                id,
                ah_notification_routing::ResponsePayload::Selection {
                    choice_id: "done".to_string(),
                },
                None,
            )
            .await;
            assert!(
                matches!(refused, Err(RouterError::PersonAnswerRequired(refused_id)) if refused_id == id),
                "an ordinary answer must be refused: {refused:?}"
            );
            let level = ah_notification_routing::record_level_triggered_response(
                &daemon,
                &SinkRegistry::new(),
                "tenant-A",
                id,
                ah_notification_routing::ResponsePayload::Acknowledge,
                None,
            )
            .await;
            assert!(
                matches!(level, Err(RouterError::PersonAnswerRequired(_))),
                "{level:?}"
            );
            let open = daemon.get_notification("tenant-A", id).await.unwrap().unwrap();
            assert!(
                !open.state.is_terminal(),
                "the request stays open: {:?}",
                open.state
            );
            ah_notification_routing::record_person_answer(
                &daemon,
                &SinkRegistry::new(),
                "tenant-A",
                id,
                ah_notification_routing::ResponsePayload::Selection {
                    choice_id: "done".to_string(),
                },
                ah_notification_routing::PersonAnswerVia::Inbox,
                "ui:test",
            )
            .await
            .expect("person answer")
            .expect("open request");
            id
        })
    };
    let resolved = ah_notification_routing::request_human_attention_via_store(
        &router,
        NotificationRecipient::User("user-1".to_string()),
        person_opts(),
        None,
        std::time::Duration::from_millis(20),
        move |notification| {
            let _ = id_tx.send(notification.id);
        },
    )
    .await
    .expect("resolved");
    let id = answers.await.expect("answers");
    assert_eq!(resolved.notification.id, id);
    assert_eq!(resolved.notification.payload.extras["answer_by"], "person");
    let row = store.get_notification("tenant-A", id).await.unwrap().unwrap();
    assert_eq!(row.payload.extras["person_answer"]["via"], "inbox");
    assert_eq!(row.payload.extras["person_answer"]["responder"], "ui:test");
    ah_notification_routing::verify_person_answer(&row, VIEW_URL).expect("the proof verifies");
    assert_eq!(
        ah_notification_routing::verify_person_answer(&row, &format!("{VIEW_URL}0")),
        Err(ah_notification_routing::PersonAnswerError::WrongProof)
    );
    // A second answer to the completed request is the 409 path.
    let again = ah_notification_routing::record_person_answer(
        &daemon,
        &SinkRegistry::new(),
        "tenant-A",
        id,
        ah_notification_routing::ResponsePayload::Acknowledge,
        ah_notification_routing::PersonAnswerVia::Inbox,
        "ui:test",
    )
    .await
    .expect("idempotent");
    assert!(again.is_none());
}

/// A writer that bypasses the router and completes the request straight in
/// the store (what an agent with write access to the database could do)
/// leaves no proof, so the waiter does not take it for the person's answer.
#[tokio::test]
async fn a_raw_store_answer_carries_no_proof() {
    let (router, store, tmp) = fresh_router_with_webui_inbox().await;
    let daemon = second_handle(&tmp).await;
    let (id_tx, id_rx) = tokio::sync::oneshot::channel();
    let forger = {
        let daemon = daemon.clone();
        tokio::spawn(async move {
            let id: uuid::Uuid = id_rx.await.expect("published id");
            let deliveries = daemon.list_deliveries(id).await.expect("deliveries");
            daemon
                .update_delivery_state(
                    deliveries[0].id,
                    ah_notification_routing::DeliveryState::Responded,
                    Some(&ah_notification_routing::ResponsePayload::Selection {
                        choice_id: "done".to_string(),
                    }),
                )
                .await
                .expect("forge delivery");
            daemon
                .update_notification_state("tenant-A", id, NotificationState::Completed)
                .await
                .expect("forge completion");
        })
    };
    let resolved = ah_notification_routing::request_human_attention_via_store(
        &router,
        NotificationRecipient::User("user-1".to_string()),
        person_opts(),
        None,
        std::time::Duration::from_millis(20),
        move |notification| {
            let _ = id_tx.send(notification.id);
        },
    )
    .await
    .expect("the store reports a response");
    forger.await.expect("forger");
    assert_eq!(
        ah_notification_routing::verify_person_answer(&resolved.notification, VIEW_URL),
        Err(ah_notification_routing::PersonAnswerError::NoProof)
    );
    // A forged proof that is not bound to this handoff's URL fails too.
    store
        .set_payload_extra(
            "tenant-A",
            resolved.notification.id,
            "person_answer",
            serde_json::json!({ "proof": "00".repeat(32) }),
        )
        .await
        .unwrap();
    let row = store
        .get_notification("tenant-A", resolved.notification.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ah_notification_routing::verify_person_answer(&row, VIEW_URL),
        Err(ah_notification_routing::PersonAnswerError::WrongProof)
    );
}

/// What only the person may see is stripped for anyone else, and the secret
/// leaves the store once the handoff ends; an ordinary request is untouched.
#[tokio::test]
async fn the_view_url_is_redacted_for_others_and_scrubbed_at_the_end() {
    let (router, store, _tmp) = fresh_router_with_webui_inbox().await;
    let mut opts = person_opts();
    opts.expect_response = false;
    let mut body = ah_notification_routing::build_new_notification(
        &NotificationRecipient::User("user-1".to_string()),
        &opts,
    );
    body.expect_response = true;
    let published = ah_notification_routing::NotificationRouter::publish(&router, body)
        .await
        .expect("publish");
    let mut seen = store.get_notification("tenant-A", published.id).await.unwrap().unwrap();
    ah_notification_routing::redact_person_only_extras(&mut seen);
    let redacted = seen.payload.extras["visual_handoff_url"].as_str().unwrap();
    assert!(!redacted.contains("/handoff/"), "{redacted}");
    let mut ordinary = store.get_notification("tenant-A", published.id).await.unwrap().unwrap();
    ordinary.payload.extras.as_object_mut().unwrap().remove("answer_by");
    ah_notification_routing::redact_person_only_extras(&mut ordinary);
    assert_eq!(ordinary.payload.extras["visual_handoff_url"], VIEW_URL);

    ah_notification_routing::scrub_person_answer_secret(&store, "tenant-A", published.id)
        .await
        .expect("scrub");
    let row = store.get_notification("tenant-A", published.id).await.unwrap().unwrap();
    assert!(row.payload.extras.get("visual_handoff_url").is_none());
    assert_eq!(row.payload.extras["answer_by"], "person");
    // With the secret gone, nobody can record a person's answer any more.
    let late = ah_notification_routing::record_person_answer(
        &store,
        &SinkRegistry::new(),
        "tenant-A",
        published.id,
        ah_notification_routing::ResponsePayload::Acknowledge,
        ah_notification_routing::PersonAnswerVia::Inbox,
        "ui:test",
    )
    .await;
    assert!(
        matches!(late, Err(RouterError::PersonAnswerUnavailable(_))),
        "{late:?}"
    );
    // Scrubbing an unknown request is not an error.
    ah_notification_routing::scrub_person_answer_secret(&store, "tenant-A", uuid::Uuid::now_v7())
        .await
        .expect("unknown id");
}

/// The view URL is the person's alone: a sink other than the inbox (whose
/// reads the daemon redacts for everyone but the person) gets the request
/// with the URL redacted. Here a route delivers the request into the user's
/// chat session as well, which injects it into an agent's chat; with the
/// URL in it, that agent could open the view and press Done as the person.
/// The inbox row keeps the URL for the person's credential.
#[tokio::test]
async fn sinks_other_than_the_inbox_never_receive_the_view_url() {
    use ah_notification_routing::sinks::chat_session_dispatch::ActiveSession;
    use ah_notification_routing::sinks::chat_session_test_dispatch::TestChatSessionDispatch;
    use ah_notification_routing::{
        ChatSessionSink, FanoutMode, MatchFilter, NewNotificationRoute, OwnerScope, SinkKind,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite:{}", tmp.path().join("nr.sqlite").display());
    let options = SqliteConnectOptions::from_str(&url).expect("parse url").create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .expect("pool");
    let store = Arc::new(NotificationStore::new(pool));
    store.run_migrations().await.expect("migrate");
    let dispatch = Arc::new(TestChatSessionDispatch::new());
    dispatch.set_active_session(
        "tenant-A",
        "user-1",
        Some(ActiveSession {
            session_id: "manager-session".to_string(),
            org_id: "tenant-A".to_string(),
            user_id: "user-1".to_string(),
        }),
    );
    let registry = SinkRegistry::new();
    registry.register(Arc::new(WebUiInboxSink::new(store.clone())));
    registry.register(Arc::new(ChatSessionSink::new(dispatch.clone())));
    for (sink_kind, priority) in [(SinkKind::ChatSession, 10), (SinkKind::WebUiInbox, 20)] {
        store
            .create_route(
                "tenant-A",
                NewNotificationRoute {
                    owner_scope: OwnerScope::User,
                    owner_id: "user-1".to_string(),
                    name: None,
                    match_filter: MatchFilter::default(),
                    sink_kind,
                    sink_config: serde_json::json!({}),
                    priority,
                    fanout: FanoutMode::AllMatching,
                    failover: None,
                    enabled: true,
                },
            )
            .await
            .expect("route");
    }
    let router = BasicNotificationRouter::new(store.clone(), registry, "tenant-A".to_string());

    // Person-answered: the chat gets the request without the URL.
    let body = ah_notification_routing::build_new_notification(
        &NotificationRecipient::User("user-1".to_string()),
        &person_opts(),
    );
    let published = ah_notification_routing::NotificationRouter::publish(&router, body)
        .await
        .expect("publish");
    let injected = dispatch.injected();
    assert_eq!(injected.len(), 1, "the route must reach the chat sink");
    let token = VIEW_URL.rsplit('/').next().unwrap();
    assert!(
        !injected[0].rendered_body.contains(token),
        "the chat (an agent's context) received the view token: {}",
        injected[0].rendered_body
    );
    assert!(
        injected[0].rendered_body.contains("signed-in Agent Harbor inbox"),
        "the chat points to the inbox: {}",
        injected[0].rendered_body
    );
    let row = store.get_notification("tenant-A", published.id).await.unwrap().unwrap();
    assert_eq!(
        row.payload.extras["visual_handoff_url"], VIEW_URL,
        "the inbox row keeps the URL for the person"
    );

    // An ordinary request's link still reaches the chat.
    let ordinary = ah_notification_routing::build_new_notification(
        &NotificationRecipient::User("user-1".to_string()),
        &RequestHumanAttentionOpts {
            answer_by_person: false,
            ..person_opts()
        },
    );
    ah_notification_routing::NotificationRouter::publish(&router, ordinary)
        .await
        .expect("publish ordinary");
    let injected = dispatch.injected();
    assert_eq!(injected.len(), 2);
    assert!(
        injected[1].rendered_body.contains(VIEW_URL),
        "{}",
        injected[1].rendered_body
    );
}
