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
