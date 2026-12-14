// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Email Channel's per-install Mailgun relay keeps each tenant's tokens
//! in the tenant's own share of the server's Mailgun token store
//! (`specs/Communication-Channels.md` § "Inbound authentication", "Mailgun
//! tokens"): a tenant's admin holds the install's signing key and can sign as
//! many requests as they like, but they fill only their own tenant's share.
//!
//! This test runs the real server and router with a token store bounded to
//! two live tokens per share (`InboundEmailApi::with_mailgun_replay_cache`),
//! so a share fills in three requests instead of 10,000. It lives in its own
//! test binary because that seam is part of this change: the relay
//! authentication tests in `email_m3.rs` compile against the code before it
//! and fail there by assertion.
//!
//! # Fakes
//!
//! See `email_relay_support` ("Fakes"): the agent behind the Email Channel is
//! a recorder, and DNS is a fixture (no DKIM verdict matters here).

mod email_relay_support;
mod inbound_email_support;

use std::sync::Arc;

use ah_bot_manager::RealEmailApiClient;
use ah_bot_manager::adapters::email::relay::MailgunReplayCache;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::email_inbound::SingleEmailClientResolver;
use ah_rest_server::inbound_email::InboundEmailApi;
use reqwest::StatusCode;

use email_relay_support::{
    MAILGUN_SECRET, MAILGUN_SECRET_B, RecordingAgent, RelayRequest, dkim_resolver_for,
    memory_config, message, seed_relay_install, serve,
};

/// Tenant B fills its share of the token store: its third fresh token is
/// refused `503` (fail closed; Mailgun retries later), while tenant A's fresh
/// tokens are still accepted, on both of A's installs, which draw on one
/// share. Accepted requests reach the agent; refused ones do not.
///
/// Falsifying mutations in `handlers/email_relay.rs`: one share for every
/// install (`MailgunReplayScope::Deployment`) — tenant B's flood fills it and
/// tenant A's fresh token is refused; a share per install (`install.id`) —
/// A's third token, on its second install, is accepted although A's share is
/// full; no token store (`MailgunVerifier::verify`) — B's third token is
/// accepted.
#[tokio::test(flavor = "multi_thread")]
async fn email_relay_mailgun_tenant_shares_are_separate_and_bounded() {
    let _ = tracing_subscriber::fmt::try_init();
    let config = memory_config();
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    state.inbound_email = Arc::new(
        InboundEmailApi::unconfigured()
            .with_mailgun_replay_cache(Arc::new(MailgunReplayCache::with_capacity_per_scope(2))),
    );
    for (tenant, bot, webhook, key) in [
        ("tenant-a", "bot-a1@acme.com", "wh-a1", MAILGUN_SECRET),
        ("tenant-a", "bot-a2@acme.com", "wh-a2", MAILGUN_SECRET),
        ("tenant-b", "bot-b@acme.com", "wh-b", MAILGUN_SECRET_B),
    ] {
        seed_relay_install(
            &state,
            tenant,
            bot,
            // Nothing is sent: the agent below replies to nobody.
            ("127.0.0.1", 9),
            serde_json::json!({
                "relay_provider": "mailgun",
                "webhook_secret": webhook,
                "relay_signing_secret": key,
            }),
        )
        .await;
    }
    let agent = Arc::new(RecordingAgent::default());
    state.email_dispatcher = Some(agent.clone());
    state.email_api_per_row = Some(Arc::new(SingleEmailClientResolver {
        client: Arc::new(RealEmailApiClient::new(dkim_resolver_for(&[]))),
    }));
    let addr = serve(config, state).await;

    let post = move |key: &'static str, webhook: &'static str, subject: &'static str| async move {
        let mail = message("sender@example.com", "bot@acme.com", subject, "body");
        RelayRequest::fresh_mailgun(key, mail.as_bytes()).post(addr, webhook).await
    };

    assert_eq!(post(MAILGUN_SECRET_B, "wh-b", "b1").await, StatusCode::OK);
    assert_eq!(post(MAILGUN_SECRET_B, "wh-b", "b2").await, StatusCode::OK);
    assert_eq!(
        post(MAILGUN_SECRET_B, "wh-b", "b3").await,
        StatusCode::SERVICE_UNAVAILABLE,
        "a full share defers its tenant's new tokens (Mailgun retries)"
    );

    assert_eq!(
        post(MAILGUN_SECRET, "wh-a1", "a1").await,
        StatusCode::OK,
        "tenant B's flood does not reach tenant A's share"
    );
    assert_eq!(post(MAILGUN_SECRET, "wh-a2", "a2").await, StatusCode::OK);
    assert_eq!(
        post(MAILGUN_SECRET, "wh-a2", "a3").await,
        StatusCode::SERVICE_UNAVAILABLE,
        "both of tenant A's installs draw on one share"
    );

    assert_eq!(
        agent.subjects(),
        vec![
            "b1".to_string(),
            "b2".to_string(),
            "a1".to_string(),
            "a2".to_string()
        ]
    );
}
