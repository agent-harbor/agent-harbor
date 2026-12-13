// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-network chat matrix — `MentionResolution::Addressed` parity
//! test (Email is the first column; XMPP / Matrix / IRC will join).
//!
//! Contract: every message that arrives at the bot's mailbox is, by
//! mailbox semantics, addressed to the bot.  The classifier therefore
//! returns Invoke on every inbound regardless of body content.  This
//! distinguishes `Addressed` adapters from `FullReadActOnMention`
//! adapters (which scan body content for `@bot` or equivalent).
//!
//! The test exercises the addressed-only contract by injecting two
//! messages from an unbound + a bound sender:
//!
//!   1. A message from an unbound sender (`charlie@nowhere.com`) is
//!      dropped by the spam-defense path BEFORE the addressed-only
//!      classifier fires — this is the M2 binding-allowlist invariant.
//!
//!   2. A message from a bound sender (`alice@example.com`) reaches
//!      the inner dispatcher unconditionally — the body contains no
//!      `@bot` mention but the mailbox semantics imply Invoke.
//!
//! This documents the contract for future XMPP / Matrix adapters that
//! join the matrix.

mod chat_matrix;
mod email_fixtures;
mod inbound_email_support;
mod irc_fixtures;
mod matrix_fixtures;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ah_bot_manager::{
    CreateChannelParams, CreateOrgInstallParams, EMAIL_CHANNEL_TYPE, EmailApiClient,
    MailpitHttpEmailApiClient, StaticDkimResolver,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::email_inbound::{
    EmailApiClientResolver, ProductionEmailDispatcher, ScriptedEmailDispatcher,
};
use email_fixtures::MailpitFixture;

const BOT_EMAIL: &str = "bot@addressed-only-acme.com";

struct SingleResolver {
    client: Arc<dyn EmailApiClient>,
}

impl EmailApiClientResolver for SingleResolver {
    fn resolve(&self, _install: &ah_bot_manager::ChatOrgInstall) -> Arc<dyn EmailApiClient> {
        self.client.clone()
    }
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
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread")]
async fn chat_matrix_addressed_only_email() {
    let _ = tracing_subscriber::fmt::try_init();

    let mailpit = MailpitFixture::start().await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    // Seed an email install pointing at Mailpit.
    let tenant = TenantContext::default();
    let channel = state
        .channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: EMAIL_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some("placeholder".to_string()),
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
        .expect("create channels");
    state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: EMAIL_CHANNEL_TYPE.to_string(),
            platform_org_id: BOT_EMAIL.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "bot_email_address": BOT_EMAIL,
                "imap_host": "127.0.0.1",
                "imap_port": 1143,
                "imap_username": "ah-test",
                "imap_password": "ah-test",
                "smtp_host": mailpit.smtp_host,
                "smtp_port": mailpit.smtp_port,
                "smtp_plaintext": true,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create install");

    // Pre-bind alice so her messages reach the inner dispatcher.
    state
        .chat_bindings
        .upsert(
            EMAIL_CHANNEL_TYPE,
            "alice@example.com",
            "alice@example.com",
            DEFAULT_TENANT_ID,
            "user-alice",
        )
        .await
        .expect("pre-bind alice");

    let inner = ScriptedEmailDispatcher::new("agent reply");
    let dispatcher = ProductionEmailDispatcher::new(
        inner.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone(),
        state.chat_bindings.clone(),
        state.chat_project_bindings.clone(),
        state.chat_org_installs.clone(),
    );

    // Alice is bound, so her mail is dispatched only with a DKIM pass of
    // example.com: this DNS fixture publishes the fixture DKIM key there
    // (real DNS would tie the test to the network and to zones nobody can
    // publish test keys in; the signature and its verification are real).
    let dkim = StaticDkimResolver::new().with_record(
        format!(
            "{}._domainkey.example.com",
            inbound_email_support::DKIM_SELECTOR
        ),
        vec![inbound_email_support::dkim_key_record()],
    );
    let client = Arc::new(MailpitHttpEmailApiClient::new(
        mailpit.http_api.clone(),
        Arc::new(dkim),
    )) as Arc<dyn EmailApiClient>;
    let resolver = Arc::new(SingleResolver {
        client: client.clone(),
    });

    state.email_dispatcher = Some(dispatcher.clone());
    state.email_api_per_row = Some(resolver.clone());

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let _serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // 1. Unbound sender — message MUST be dropped before the
    //    addressed-only classifier fires (M2 binding allowlist).
    mailpit
        .inject(
            "charlie@nowhere.com",
            BOT_EMAIL,
            "unbound message",
            "no @bot mention here",
        )
        .await
        .expect("inject unbound");

    // 2. Bound sender, body does NOT contain `@bot`.  The
    //    addressed-only contract says the message still invokes the
    //    agent — the mailbox-membership is the address signal.
    let alice_mail = inbound_email_support::unsigned_message(
        "alice@example.com",
        "addressed-only contract",
        "this body has no at-mention but the mailbox is the address",
    )
    .replace("To: Alice <alice@gmail.com>", &format!("To: {BOT_EMAIL}"));
    mailpit
        .inject_raw(
            "alice@example.com",
            BOT_EMAIL,
            inbound_email_support::dkim_sign(&alice_mail, "example.com").as_bytes(),
        )
        .await
        .expect("inject bound");

    // Wait for at least one inner-dispatch.
    let inner_clone = inner.clone();
    let ok = wait_until(Duration::from_secs(15), || {
        let ic = inner_clone.clone();
        async move { !ic.seen().is_empty() }
    })
    .await;
    assert!(ok, "bound sender's addressed-only message reaches inner");

    // Give the supervisor a couple more cycles to drain the unbound
    // message (which should be dropped, not dispatched).
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Inner dispatcher must contain exactly ONE event (alice's), not
    // two (charlie's was dropped before the classifier).
    let seen = inner.seen();
    assert_eq!(
        seen.len(),
        1,
        "addressed-only: bound sender invokes, unbound sender drops; got {} seen events",
        seen.len()
    );
    let (install, event) = &seen[0];
    assert_eq!(install.platform_org_id, BOT_EMAIL);
    assert_eq!(event.parsed.from, "alice@example.com");
}

// ---------------------------------------------------------------------------
// WhatsApp column — Addressed-only contract
// ---------------------------------------------------------------------------
//
// WhatsApp's `MentionResolution` is `Addressed`: every inbound from a
// known phone number IS addressed to the bot, regardless of body
// content.  The matrix scenario pushes 3 ambient text messages from
// a bound sender and asserts the scripted inner dispatcher recorded
// 3 events — confirming the classifier returns Invoke
// unconditionally.

#[tokio::test(flavor = "multi_thread")]
async fn chat_matrix_addressed_only_whatsapp() {
    use ah_bot_manager::MockWhatsAppApiClient;
    use chat_matrix::ChatMatrixAdapter;
    use chat_matrix::adapters::whatsapp::WhatsAppMatrixAdapter;

    let _ = tracing_subscriber::fmt::try_init();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        // The matrix harness must NOT share an in-memory DB across
        // tests — each `:memory:` opens a fresh SQLite pool which the
        // encryption layer authenticates against, but the aliasing
        // behaviour in shared-cache mode bites us elsewhere.  A
        // unique temp-file keeps WAL semantics + isolation.
        database_path: {
            use std::sync::atomic::{AtomicU64, Ordering};
            static N: AtomicU64 = AtomicU64::new(0);
            let pid = std::process::id();
            let n = N.fetch_add(1, Ordering::SeqCst);
            let p = std::env::temp_dir().join(format!(
                "ah_matrix_addressed_only_whatsapp_{pid}_{n}.sqlite"
            ));
            let _ = std::fs::remove_file(&p);
            format!("sqlite:{}", p.display())
        },
        ..ServerConfig::default()
    };

    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let adapter = WhatsAppMatrixAdapter::new();
    let ctx = adapter
        .setup_install_with_binding(&mut state, "ws-whatsapp-addressed-only")
        .await;

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let _serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Push 3 ambient text messages.  Every one is treated as
    // addressed-to-the-bot by the classifier — the bound sender's
    // phone number IS the address signal.
    for i in 0..3 {
        adapter
            .push_ambient_event(addr, &ctx, &format!("addressed-only ambient {i}"))
            .await
            .expect("push ambient");
    }

    // Wait for 3 outbound replies (one per inbound).  The wrapper
    // captures every outbound through the mock client's outbox.
    let mock = ctx
        .mock_client
        .clone()
        .downcast::<MockWhatsAppApiClient>()
        .expect("downcast whatsapp mock");
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        if mock.text_outbox().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let outbox = mock.text_outbox();
    assert_eq!(
        outbox.len(),
        3,
        "addressed-only whatsapp: every inbound from a bound sender invokes the agent; \
         got {} outbound replies",
        outbox.len()
    );
    for call in &outbox {
        assert_eq!(call.to, "14155556789");
    }
}
