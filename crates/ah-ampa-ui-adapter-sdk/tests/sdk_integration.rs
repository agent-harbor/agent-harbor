// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end integration test for the AMPA UI-automation adapter SDK
//! (Phase E.4) — composes the real
//! [`ah_notification_routing::BasicNotificationRouter`] + an on-disk
//! sqlite store + the `WebUiInboxSink` against the SDK's [`UiAdapter`]
//! and verifies:
//!
//! 1. Building a `UiAdapter` from the canonical Mastodon UI-automation
//!    manifest fixture (the same one E.1 ships).
//! 2. Calling [`UiAdapter::request_human_attention`] publishes a
//!    notification carrying [`NotificationSource::AmpaAdapter`] with
//!    the install identity the SDK was built with — the per-test
//!    install_id round-trips verbatim through the inbox.
//! 3. Setting `may_request_human_attention = false` on the manifest
//!    makes [`UiAdapter::request_human_attention`] return
//!    [`SdkError::ManifestForbidsHumanAttention`] **before** the
//!    router is consulted: the inbox stays empty.
//! 4. The correlation_id helpers ([`PendingCorrelations`]) round-trip
//!    a response payload.
//!
//! Every test opens a fresh on-disk sqlite database in a tempdir; the
//! spec forbids `:memory:` so the database is a real file the TtlReaper
//! could query.

use ah_ampa_manifest::AdapterManifest;
use ah_ampa_ui_adapter_sdk::{
    AmpaAttentionOpts, BuildError, CorrelationId, PendingCorrelations, SdkError, UiAdapterBuilder,
    allows_human_attention,
};
use ah_notification_routing::{
    AttentionKind, BasicNotificationRouter, ContentFormat, ListNotificationsFilters,
    NotificationKind, NotificationRecipient, NotificationSource, NotificationStore,
    ResponsePayload, SinkRegistry, Urgency, WebUiInboxSink,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::str::FromStr;
use std::sync::Arc;
use tempfile::TempDir;

/// Build a fresh router backed by a per-test sqlite tempfile (NOT
/// `:memory:` — the spec forbids it) plus the WebUI inbox sink.  Returns
/// the router, the store handle (so the test can introspect inbox
/// contents), and the tempdir handle (kept alive for the test's
/// lifetime).
async fn fresh_router_with_webui_inbox()
-> (BasicNotificationRouter, Arc<NotificationStore>, TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("sdk_integration.sqlite");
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

/// Load the E.1 Mastodon UI-automation fixture.  Tests share this so
/// the SDK is exercised against a manifest a real adapter author would
/// ship.
fn load_mastodon_ui_manifest() -> AdapterManifest {
    // The fixture lives next to the manifest crate's tests; reading it
    // by relative path keeps the SDK tests free of fixture
    // duplication.  CARGO_MANIFEST_DIR for this crate is the SDK; walk
    // back up one level to the workspace.
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("ah-ampa-manifest")
        .join("tests")
        .join("fixtures")
        .join("mastodon_ui_v1_1.json");
    let s = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read fixture {}: {e}", path.display()));
    let (manifest, _warnings) = AdapterManifest::parse_json_str(&s).expect("parse fixture");
    manifest
}

fn sample_attention_opts() -> AmpaAttentionOpts {
    AmpaAttentionOpts {
        // The SDK rewrites these two with the adapter's identity; the
        // placeholder values verify the SDK is doing the override.
        install_id: "placeholder-will-be-overwritten".to_string(),
        adapter: "placeholder-will-be-overwritten".to_string(),
        kind: AttentionKind::LoginExpired,
        title: "Mastodon session expired".to_string(),
        body: Some("Re-authenticate via the screencast URL.".to_string()),
        body_format: ContentFormat::Markdown,
        urgency: Urgency::High,
        expect_response: false,
        response_schema: None,
        expires_in_secs: None,
        visual_handoff_url: Some("https://host.example/screencast/mastodon-1".to_string()),
    }
}

#[tokio::test]
async fn sdk_integration_publishes_attention_with_real_router() {
    let (router, store, _tmp) = fresh_router_with_webui_inbox().await;
    let manifest = load_mastodon_ui_manifest();

    // Sanity: the fixture opts in to human-attention.  If this ever
    // flips, the SDK boundary test below would become meaningless.
    assert!(
        allows_human_attention(&manifest),
        "Mastodon UI fixture must allow human attention"
    );

    let adapter = UiAdapterBuilder::new()
        .with_install("mastodon-install-77".to_string(), "mastodon".to_string())
        .with_manifest(manifest)
        .build_browser()
        .expect("build_browser");

    let recipient = NotificationRecipient::User("operator-1".to_string());
    let out = adapter
        .request_human_attention(
            &router,
            recipient.clone(),
            "tenant-A".to_string(),
            sample_attention_opts(),
        )
        .await
        .expect("request_human_attention");
    assert!(out.is_none(), "fire-and-forget returns Ok(None)");

    let rows = store
        .list_notifications("tenant-A", &recipient, &ListNotificationsFilters::default())
        .await
        .expect("list_notifications");
    assert_eq!(rows.len(), 1, "exactly one notification in the inbox");
    let n = &rows[0];

    // LoginExpired collapses to AmpaAttention at the bridge boundary.
    assert_eq!(n.kind, NotificationKind::AmpaAttention);
    assert_eq!(n.urgency, Urgency::High);

    // The notification carries the SDK's install identity — NOT the
    // placeholders the test passed in via AmpaAttentionOpts.  This is
    // the load-bearing test for the SDK's source-identity rewrite.
    match &n.source {
        NotificationSource::AmpaAdapter { install_id, .. } => {
            assert_eq!(install_id, "mastodon-install-77");
        }
        other => panic!("expected AmpaAdapter source, got {other:?}"),
    }
    assert_eq!(n.source.kind_str(), "ampa_adapter");
    assert_eq!(n.source.ref_str().as_deref(), Some("mastodon-install-77"));

    // The visual_handoff_url is preserved verbatim from the opts.
    let url = n
        .payload
        .extras
        .get("visual_handoff_url")
        .and_then(|v| v.as_str())
        .expect("visual_handoff_url present");
    assert_eq!(url, "https://host.example/screencast/mastodon-1");
}

#[tokio::test]
async fn sdk_integration_enforces_manifest_flag_against_real_router() {
    let (router, store, _tmp) = fresh_router_with_webui_inbox().await;
    let mut manifest = load_mastodon_ui_manifest();
    // Flip the flag off so the SDK should refuse.
    manifest.capabilities.may_request_human_attention = false;
    assert!(!allows_human_attention(&manifest));

    let adapter = UiAdapterBuilder::new()
        .with_install(
            "mastodon-install-blocked".to_string(),
            "mastodon".to_string(),
        )
        .with_manifest(manifest)
        .build_browser()
        .expect("build_browser");

    let recipient = NotificationRecipient::User("operator-1".to_string());
    let err = adapter
        .request_human_attention(
            &router,
            recipient.clone(),
            "tenant-A".to_string(),
            sample_attention_opts(),
        )
        .await
        .expect_err("manifest forbids");
    assert!(matches!(err, SdkError::ManifestForbidsHumanAttention));

    // Inbox must be empty — the SDK refused before the router was
    // consulted.
    let rows = store
        .list_notifications("tenant-A", &recipient, &ListNotificationsFilters::default())
        .await
        .expect("list_notifications");
    assert_eq!(rows.len(), 0, "router must not have been consulted");
}

#[tokio::test]
async fn sdk_integration_correlation_id_round_trip() {
    let pending = PendingCorrelations::new();
    let (id, rx) = pending.register().await;
    let id_str = id.as_str().to_string();
    assert_eq!(pending.len().await, 1);

    // Simulate the host delivering an attention_response carrying the
    // same correlation_id.
    let payload = ResponsePayload::Text {
        value: "operator typed 654321".to_string(),
    };
    pending.resolve(&id, payload.clone()).await.expect("resolve");

    // Awaiting future resolves with the payload.
    let received = rx.await.expect("recv");
    assert_eq!(received, payload);
    assert!(pending.is_empty().await);

    // A second resolve attempt fails with Unknown — the id was consumed.
    let err = pending
        .resolve(&CorrelationId(id_str), ResponsePayload::Acknowledge)
        .await
        .expect_err("already consumed");
    assert!(
        matches!(err, ah_ampa_ui_adapter_sdk::CorrelationError::Unknown(_)),
        "second resolve must report Unknown"
    );
}

#[tokio::test]
async fn sdk_integration_build_browser_requires_ui_automation_manifest() {
    let mut manifest = load_mastodon_ui_manifest();
    // The fixture is ui_automation; demonstrate the negative case by
    // flipping the class.
    manifest.capabilities.adapter_class = ah_ampa_manifest::AdapterClass::ApiNative;
    let err = UiAdapterBuilder::new()
        .with_install("x".to_string(), "y".to_string())
        .with_manifest(manifest)
        .build_browser()
        .expect_err("rejects non-ui_automation");
    assert!(matches!(err, BuildError::NotUiAutomation { .. }));
}
