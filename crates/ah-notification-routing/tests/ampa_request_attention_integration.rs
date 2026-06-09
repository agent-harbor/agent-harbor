// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end integration test for the AMPA adapter-side bridge
//! (`ampa_request_human_attention` + `ampa_publish_rate_limit`) against
//! the real [`BasicNotificationRouter`] + sqlite-backed
//! [`NotificationStore`].
//!
//! Covers the AMPA v1.1 Milestone E.3 wire shape:
//!   1. Call `ampa_request_human_attention` with `expect_response =
//!      false`; verify the notification lands in the inbox via
//!      `store.list_notifications` with the correct
//!      [`NotificationKind`] (collapsed via
//!      [`AttentionKind::to_ampa_notification_kind`]),
//!      [`NotificationSource::AmpaAdapter`] with the install_id
//!      preserved, and `payload.extras.attention_kind` /
//!      `visual_handoff_url` keys.
//!   2. Call `ampa_request_human_attention` with
//!      `AttentionKind::AccountFlagged` — verify the kind promotes to
//!      [`NotificationKind::AmpaAccountFlagged`] (the only distinct
//!      AMPA kind, every other variant collapses to
//!      [`NotificationKind::AmpaAttention`]).
//!   3. Call `ampa_publish_rate_limit` — verify the notification
//!      surfaces with [`NotificationKind::AmpaRateLimit`] and
//!      `expect_response = false`.

use ah_notification_routing::{
    AmpaAttentionOpts, AmpaRateLimitOpts, AttentionKind, BasicNotificationRouter, ContentFormat,
    ListNotificationsFilters, NotificationKind, NotificationRecipient, NotificationSource,
    NotificationState, NotificationStore, SinkRegistry, Urgency, WebUiInboxSink,
    ampa_publish_rate_limit, ampa_request_human_attention,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::str::FromStr;
use std::sync::Arc;
use tempfile::TempDir;

/// Build a fresh router backed by a per-test sqlite tempfile (NOT
/// `:memory:` — the spec forbids it).  Returns the router plus the
/// store plus the tempdir handle so the test can keep the file alive
/// for the duration of the test.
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

fn sample_ampa_opts() -> AmpaAttentionOpts {
    AmpaAttentionOpts {
        install_id: "twitter-install-1".to_string(),
        adapter: "twitter".to_string(),
        kind: AttentionKind::TwoFactor,
        title: "Twitter 2FA code".to_string(),
        body: Some("Enter the code sent to your trusted device".to_string()),
        body_format: ContentFormat::Markdown,
        urgency: Urgency::High,
        expect_response: false,
        response_schema: None,
        expires_in_secs: None,
        visual_handoff_url: Some("https://host.example/screencast/twitter-1".to_string()),
    }
}

#[tokio::test]
async fn ampa_fire_and_forget_publish_lands_in_inbox_with_correct_shape() {
    let (router, store, _tmp) = fresh_router_with_webui_inbox().await;
    let recipient = NotificationRecipient::User("operator-1".to_string());

    let out = ampa_request_human_attention(
        &router,
        recipient.clone(),
        "tenant-A".to_string(),
        sample_ampa_opts(),
    )
    .await
    .expect("ampa_request_human_attention");
    assert_eq!(out, None, "fire-and-forget returns Ok(None)");

    let rows = store
        .list_notifications("tenant-A", &recipient, &ListNotificationsFilters::default())
        .await
        .expect("list_notifications");
    assert_eq!(rows.len(), 1, "exactly one notification in the inbox");
    let n = &rows[0];

    // TwoFactor collapses to AmpaAttention at the router boundary.
    assert_eq!(n.kind, NotificationKind::AmpaAttention);
    assert_eq!(n.urgency, Urgency::High);

    // The store round-trips the source discriminator + ref
    // (install_id); the `adapter` field is reconstructed as an empty
    // string because the A.2 store schema doesn't have a column for
    // it (matches the existing automation-source round-trip
    // limitation).  Verify what the store guarantees.
    match &n.source {
        NotificationSource::AmpaAdapter { install_id, .. } => {
            assert_eq!(install_id, "twitter-install-1");
        }
        other => panic!("expected AmpaAdapter source, got {other:?}"),
    }
    assert_eq!(n.source.kind_str(), "ampa_adapter");
    assert_eq!(n.source.ref_str().as_deref(), Some("twitter-install-1"));

    // Payload extras carry the visual_handoff_url + the preserved
    // attention_kind discriminator.
    let url = n
        .payload
        .extras
        .get("visual_handoff_url")
        .and_then(|v| v.as_str())
        .expect("visual_handoff_url present");
    assert_eq!(url, "https://host.example/screencast/twitter-1");
    let kind = n
        .payload
        .extras
        .get("attention_kind")
        .and_then(|v| v.as_str())
        .expect("attention_kind present");
    assert_eq!(kind, "two_factor");

    // After fire-and-forget through the WebUI inbox the parent walks
    // straight through to Completed.
    assert_eq!(n.state, NotificationState::Completed);
}

#[tokio::test]
async fn ampa_account_flagged_routes_to_distinct_kind() {
    let (router, store, _tmp) = fresh_router_with_webui_inbox().await;
    let recipient = NotificationRecipient::User("operator-2".to_string());
    let mut opts = sample_ampa_opts();
    opts.kind = AttentionKind::AccountFlagged;
    opts.title = "Twitter account flagged for review".to_string();
    opts.visual_handoff_url = None;

    let _ = ampa_request_human_attention(&router, recipient.clone(), "tenant-A".to_string(), opts)
        .await
        .expect("ampa_request_human_attention");

    let rows = store
        .list_notifications("tenant-A", &recipient, &ListNotificationsFilters::default())
        .await
        .expect("list_notifications");
    assert_eq!(rows.len(), 1);
    // AccountFlagged is the only AttentionKind that promotes to a
    // distinct AMPA kind — every other variant collapses to
    // AmpaAttention.  Operators rely on this split to route
    // account-standing alerts through escalated sinks.
    assert_eq!(rows[0].kind, NotificationKind::AmpaAccountFlagged);
    let kind = rows[0]
        .payload
        .extras
        .get("attention_kind")
        .and_then(|v| v.as_str())
        .expect("attention_kind present");
    assert_eq!(kind, "account_flagged");
    // No visual_handoff_url when none was provided.
    assert!(rows[0].payload.extras.get("visual_handoff_url").is_none());
}

#[tokio::test]
async fn ampa_rate_limit_publishes_distinct_kind() {
    let (router, store, _tmp) = fresh_router_with_webui_inbox().await;
    let recipient = NotificationRecipient::User("operator-3".to_string());
    let opts = AmpaRateLimitOpts {
        install_id: "twitter-install-2".to_string(),
        adapter: "twitter".to_string(),
        title: "Twitter API rate limit reached".to_string(),
        body: Some("Quota exhausted; retry after 15 minutes.".to_string()),
        urgency: Urgency::Medium,
        current_rate_limited_until: None,
    };

    ampa_publish_rate_limit(&router, recipient.clone(), "tenant-A".to_string(), opts)
        .await
        .expect("ampa_publish_rate_limit");

    let rows = store
        .list_notifications("tenant-A", &recipient, &ListNotificationsFilters::default())
        .await
        .expect("list_notifications");
    assert_eq!(rows.len(), 1);
    let n = &rows[0];
    assert_eq!(n.kind, NotificationKind::AmpaRateLimit);
    assert_eq!(n.urgency, Urgency::Medium);
    assert!(
        !n.expect_response,
        "rate-limit notifications are fire-and-forget"
    );
    match &n.source {
        NotificationSource::AmpaAdapter { install_id, .. } => {
            assert_eq!(install_id, "twitter-install-2");
        }
        other => panic!("expected AmpaAdapter source, got {other:?}"),
    }
}
