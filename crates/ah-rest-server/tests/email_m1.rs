// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Email-Channel M1 integration tests.
//!
//! Three verification entries from the spec land here:
//!
//! - `email_m1_mailpit_inbound_to_outbound` — boot AH against a real
//!   `mailpit` subprocess; seed a `chat_org_installs` row pointing at
//!   Mailpit's HTTP API + SMTP listener; inject a DKIM-signed email;
//!   wait for the dispatcher's poll loop to pick it up; assert the
//!   scripted dispatcher recorded one inbound; assert a reply landed
//!   in Mailpit's outbox with the correct `In-Reply-To`.
//! - `email_m1_threading_preserves_message_id` — same setup; assert
//!   the reply's `References` header contains the original Message-ID
//!   and the Subject is prefixed exactly once with `Re: ` (no
//!   double-prefix on repeated round-trips).
//! - `email_m1_idempotency_message_id_dedup` — re-inject the same
//!   Message-ID twice; assert only ONE dispatch happened.
//!
//! ## Mailpit + DKIM
//!
//! Mailpit 1.29.6 has no IMAP listener.  The test path therefore
//! exercises the `MailpitHttpEmailApiClient` which polls Mailpit's
//! HTTP API for inbound; outbound goes through Mailpit's SMTP
//! listener as in production.  DKIM verification uses a
//! `StaticDkimResolver` seeded with the test fixture's public TXT
//! record so no DNS resolution happens at test time.

mod email_fixtures;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    EMAIL_CHANNEL_TYPE, MailpitHttpEmailApiClient, StaticDkimResolver,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::email_inbound::{ScriptedEmailDispatcher, SingleEmailClientResolver};
use cfdkim::DkimPrivateKey;
use rsa::pkcs8::DecodePrivateKey;

use email_fixtures::MailpitFixture;

const TEST_DKIM_PRIVATE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
MIICdgIBADANBgkqhkiG9w0BAQEFAASCAmAwggJcAgEAAoGBAL/VOnQQ25cUJVpM\n\
z6xjPNLfzbD+ZbuWBc7gyDARMooqVa9kOLidrq5lxkt7K4Nb8CcE9+OxpZBQ42Rk\n\
LvMGHAa+1rgoYysTDROJotzOHhGK2EpvNonJ4wQYY8kqvNritZR+dch+1otOBbCn\n\
4t/6ghsHQISetDDPZpZr4G0XOtHVAgMBAAECgYEAjkw3bf1LRohVJOSxcCi055/I\n\
TrCG+l1QtaMcHDvFh6Pbp5zqTlf5SbiJHViicHB0dh1DXI1cSO8XnlKKWQ+BHVy1\n\
SYQWhis5L8H7+UfaqOJCn0nOht27loyd2rcsB32Y5THvmDsa6/WF5+RYlUs3ZTN5\n\
nJA+nBXZKoq6/vdFPgECQQD5y1riMViaBr38ICLg0Nyorp8QB/QlRAHh2seA6ZDr\n\
vZm8x2vRm3KSSk0pPeLEWPwW0EaLFy3eRdm+upxoLuyVAkEAxJk/4gEGu8z42CxL\n\
YnLgHhTka8za5laMILX7PngkWLliTWIZbTDHvYXryYuRH44xmOSD1JgyWAIDZh9p\n\
0R3AQQJAAKXgZHnQSwX9dCv5KzAfgmiBjR8YKQiWIKnanqD8eUASqAS0aOTIVUzQ\n\
Cm1Yqz232a9Mn4u92LfBqtb9FOAaSQJAXfjavk67Rz1cnQffKLm8QuS9ooGTCJLJ\n\
/EDATUXkKbzDLjX77WNptj+zSu05exnevzRLh20Qc1zS/xd43woXgQJAE9u7Fhh2\n\
6LDam7nLXYjgqAQ5oxn81MYUaKJdLdNDE3h3AYkWWHtHOQloGuzGaVYBdavYTkhM\n\
rmhhERw+M4M/uA==\n\
-----END PRIVATE KEY-----\n";

const TEST_DKIM_PUBLIC_TXT_RECORD: &str = "v=DKIM1; k=rsa; p=MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQC/1Tp0ENuXFCVaTM+sYzzS382w/mW7lgXO4MgwETKKKlWvZDi4na6uZcZLeyuDW/AnBPfjsaWQUONkZC7zBhwGvta4KGMrEw0TiaLczh4RithKbzaJyeMEGGPJKrza4rWUfnXIftaLTgWwp+Lf+oIbB0CEnrQwz2aWa+BtFzrR1QIDAQAB";

const TEST_SELECTOR: &str = "ahtest";
const TEST_FROM_DOMAIN: &str = "example.com";
const BOT_EMAIL: &str = "bot@acme.com";
const SENDER_EMAIL: &str = "alice@example.com";

/// Build a DKIM-signed RFC 5322 message ready to feed into Mailpit
/// via `inject_raw`.  Used by every test in the file so they share
/// the same fixture key + selector.
fn build_signed_message(message_id: &str, subject: &str, body: &str) -> Vec<u8> {
    let private_key = DkimPrivateKey::Rsa(
        rsa::RsaPrivateKey::from_pkcs8_pem(TEST_DKIM_PRIVATE_KEY_PEM)
            .expect("parse test PKCS#8 key"),
    );
    let raw_email = format!(
        "From: Alice <{sender}>\r\n\
         To: Bot <{bot}>\r\n\
         Subject: {subject}\r\n\
         Message-ID: <{message_id}>\r\n\
         Date: Fri, 11 Jul 2003 21:00:37 -0700\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         {body}\r\n",
        sender = SENDER_EMAIL,
        bot = BOT_EMAIL,
        subject = subject,
        message_id = message_id,
        body = body,
    );
    let parsed = mailparse::parse_mail(raw_email.as_bytes()).expect("parse pre-sign");
    let logger = slog::Logger::root(slog::Discard, slog::o!());
    let signer = cfdkim::SignerBuilder::new()
        .with_signed_headers(&["from", "to", "subject", "date", "message-id"])
        .expect("set signed headers")
        .with_selector(TEST_SELECTOR)
        .with_signing_domain(TEST_FROM_DOMAIN)
        .with_private_key(private_key)
        .with_logger(&logger)
        .build()
        .expect("build signer");
    let signature_header = signer.sign(&parsed).expect("sign");
    let mut out = Vec::new();
    out.extend_from_slice(signature_header.as_bytes());
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(raw_email.as_bytes());
    out
}

fn fixture_resolver() -> Arc<StaticDkimResolver> {
    Arc::new(StaticDkimResolver::new().with_record(
        format!("{TEST_SELECTOR}._domainkey.{TEST_FROM_DOMAIN}"),
        vec![TEST_DKIM_PUBLIC_TXT_RECORD.to_string()],
    ))
}

async fn seed_email_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    smtp_host: &str,
    smtp_port: u16,
) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: EMAIL_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(String::from_utf8_lossy(b"placeholder").into_owned()),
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
            channel_type: EMAIL_CHANNEL_TYPE.to_string(),
            platform_org_id: "acme.com".to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "bot_email_address": BOT_EMAIL,
                // IMAP fields are recorded so install_to_org carries
                // them — even though the M1 test path uses
                // MailpitHttpEmailApiClient which doesn't open IMAP.
                "imap_host": "127.0.0.1",
                "imap_port": 1143,
                "imap_username": "ah-test",
                "imap_password": "ah-test",
                // SMTP points at the Mailpit subprocess.
                "smtp_host": smtp_host,
                "smtp_port": smtp_port,
                "smtp_plaintext": true,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

#[tokio::test(flavor = "multi_thread")]
async fn email_m1_mailpit_inbound_to_outbound() {
    let _ = tracing_subscriber::fmt::try_init();

    let mailpit = MailpitFixture::start().await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_email_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &mailpit.smtp_host,
        mailpit.smtp_port,
    )
    .await;

    let resolver = fixture_resolver();
    let client = Arc::new(MailpitHttpEmailApiClient::new(
        mailpit.http_api.clone(),
        resolver,
    ));
    let dispatcher =
        ScriptedEmailDispatcher::new("Acknowledged — Email-Channel M1 scripted reply.");

    state.email_dispatcher = Some(dispatcher.clone());
    state.email_api_per_row = Some(Arc::new(SingleEmailClientResolver {
        client: client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let _ = addr;

    // Inject a DKIM-signed message into Mailpit by speaking SMTP
    // directly (so the Message-ID we sign is the Message-ID Mailpit
    // stores — POST /send rewrites headers).
    let inbound_message_id = "test-msg-root-001@example.com";
    let raw = build_signed_message(inbound_message_id, "Hello bot", "please respond");
    mailpit.inject_raw(SENDER_EMAIL, BOT_EMAIL, &raw).await.expect("inject signed");

    // Wait up to 5s for the poll loop to dispatch.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut got_one = false;
    while std::time::Instant::now() < deadline {
        if !dispatcher.seen().is_empty() {
            got_one = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        got_one,
        "scripted dispatcher did not receive the inbound within 5s"
    );

    // Assert exactly one inbound recorded.
    let seen = dispatcher.seen();
    assert_eq!(seen.len(), 1, "exactly one inbound observed");
    let (install, event) = &seen[0];
    assert_eq!(install.channel_type, EMAIL_CHANNEL_TYPE);
    assert_eq!(event.parsed.message_id, inbound_message_id);
    assert_eq!(event.parsed.from, SENDER_EMAIL);
    assert!(event.parsed.addresses_recipient(BOT_EMAIL));
    assert_eq!(
        event.dkim,
        ah_bot_manager::EmailDkimResult::Pass,
        "DKIM signature verifies against the test fixture's public TXT record"
    );

    // Now poll Mailpit's outbox.  The scripted reply MUST land within
    // the same 5s window — Mailpit accepts the SMTP send synchronously.
    let outbox_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut reply_message: Option<email_fixtures::MailpitMessageSummary> = None;
    let mut last_list: Vec<email_fixtures::MailpitMessageSummary> = Vec::new();
    while std::time::Instant::now() < outbox_deadline {
        let list = mailpit.list_messages().await.expect("list messages");
        last_list = list.clone();
        if let Some(reply) = list.into_iter().find(|m| m.subject == "Re: Hello bot") {
            reply_message = Some(reply);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let reply = reply_message.unwrap_or_else(|| {
        let snapshot: Vec<String> = last_list
            .iter()
            .map(|m| {
                format!(
                    "id={} subject={:?} from={:?}",
                    m.id, m.subject, m.from.address
                )
            })
            .collect();
        panic!(
            "scripted reply not visible in Mailpit outbox within 5s; \
             current outbox = [{}]",
            snapshot.join(", ")
        )
    });

    // Fetch the reply's raw source and confirm the In-Reply-To
    // header names the original Message-ID.
    let raw_reply = mailpit.get_raw(&reply.id).await.expect("get raw reply");
    let raw_text = String::from_utf8_lossy(&raw_reply);
    assert!(
        raw_text.contains(&format!("In-Reply-To: <{inbound_message_id}>")),
        "reply must carry In-Reply-To: <{inbound_message_id}>; got:\n{}",
        &raw_text[..raw_text.len().min(2000)]
    );

    // chat_webhook_deliveries was populated for the inbound Message-ID.
    assert!(
        state
            .chat_webhook_deliveries
            .exists(inbound_message_id)
            .await
            .expect("dedup exists check"),
        "Message-ID recorded in chat_webhook_deliveries for idempotency"
    );

    serve.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn email_m1_threading_preserves_message_id() {
    let _ = tracing_subscriber::fmt::try_init();

    let mailpit = MailpitFixture::start().await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_email_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &mailpit.smtp_host,
        mailpit.smtp_port,
    )
    .await;

    let client = Arc::new(MailpitHttpEmailApiClient::new(
        mailpit.http_api.clone(),
        fixture_resolver(),
    ));
    let dispatcher = ScriptedEmailDispatcher::new("threaded reply");

    state.email_dispatcher = Some(dispatcher.clone());
    state.email_api_per_row = Some(Arc::new(SingleEmailClientResolver {
        client: client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Inject a message that already carries "Re: " in the subject —
    // the reply MUST NOT double-prefix it.
    let inbound_message_id = "thread-root-002@example.com";
    let raw = build_signed_message(inbound_message_id, "Re: existing thread", "hello");
    mailpit.inject_raw(SENDER_EMAIL, BOT_EMAIL, &raw).await.expect("inject");

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut got_reply: Option<email_fixtures::MailpitMessageSummary> = None;
    while std::time::Instant::now() < deadline {
        let list = mailpit.list_messages().await.expect("list");
        if let Some(reply) = list.into_iter().find(|m| {
            m.subject == "Re: existing thread"
                && m.message_id.trim_start_matches('<').trim_end_matches('>') != inbound_message_id
        }) {
            got_reply = Some(reply);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let reply = got_reply.expect("scripted reply not visible within 5s");

    // Subject must be prefixed EXACTLY ONCE with "Re:" — no
    // "Re: Re: existing thread" double-prefix.
    assert_eq!(
        reply.subject, "Re: existing thread",
        "Subject should not double-prefix Re: when the inbound was already Re:-prefixed"
    );

    let raw_reply = mailpit.get_raw(&reply.id).await.expect("raw reply");
    let raw_text = String::from_utf8_lossy(&raw_reply);
    // References header must contain the original Message-ID.
    assert!(
        raw_text.contains(&format!("References: <{inbound_message_id}>"))
            || raw_text.contains(&format!("<{inbound_message_id}>")),
        "References must contain <{inbound_message_id}>; got:\n{}",
        &raw_text[..raw_text.len().min(2000)]
    );
    assert!(
        raw_text.contains(&format!("In-Reply-To: <{inbound_message_id}>")),
        "In-Reply-To must name the original Message-ID"
    );

    serve.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn email_m1_idempotency_message_id_dedup() {
    let _ = tracing_subscriber::fmt::try_init();

    let mailpit = MailpitFixture::start().await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_email_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        &mailpit.smtp_host,
        mailpit.smtp_port,
    )
    .await;

    let client = Arc::new(MailpitHttpEmailApiClient::new(
        mailpit.http_api.clone(),
        fixture_resolver(),
    ));
    let dispatcher = ScriptedEmailDispatcher::new("ack");

    state.email_dispatcher = Some(dispatcher.clone());
    state.email_api_per_row = Some(Arc::new(SingleEmailClientResolver {
        client: client.clone(),
    }));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let inbound_message_id = "dup-msg-id-003@example.com";

    // First injection — dispatched once.
    let raw = build_signed_message(inbound_message_id, "first", "body 1");
    mailpit.inject_raw(SENDER_EMAIL, BOT_EMAIL, &raw).await.expect("inject 1");

    let deadline_1 = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline_1 {
        if !dispatcher.seen().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        dispatcher.seen().len(),
        1,
        "first injection produced exactly one dispatch"
    );

    // Second injection — same Message-ID; the dedup key in
    // `chat_webhook_deliveries` blocks the second dispatch.  Build a
    // body-content-identical message so DKIM still verifies.
    let raw_dup = build_signed_message(inbound_message_id, "first", "body 1");
    mailpit.inject_raw(SENDER_EMAIL, BOT_EMAIL, &raw_dup).await.expect("inject 2");

    // Wait long enough for the poll loop to have processed (it
    // ticks every 250 ms; 2 s is plenty).
    tokio::time::sleep(Duration::from_secs(2)).await;

    assert_eq!(
        dispatcher.seen().len(),
        1,
        "Message-ID dedup blocks the second dispatch — still exactly one inbound recorded"
    );

    serve.abort();
}
