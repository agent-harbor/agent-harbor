// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inbound Email M8: the self-hosted backends — the IMAP catch-all source and
//! the agent-mailbox relay webhooks (Mailgun, SendGrid, Postmark) — feed the
//! same ingestion and purpose dispatch as the inbound message API, and the
//! front door rate-limits signed adapter traffic per adapter key
//! (`specs/Communication-Channels.md` §"Inbound email: agent mailboxes").
//!
//! Every test runs the real server: the production router and handlers, the
//! real DKIM / DMARC verifier, the in-process queue, the dispatcher the server
//! starts, the database-backed login mailboxes and the Email Channel's own
//! `ProductionEmailDispatcher`. The IMAP source is the one the server starts
//! from its `[inbound-email.imap]` configuration, talking IMAP over TCP to a
//! mailbox server. Outcomes are read back from the server's audit log.
//!
//! # Fakes
//!
//! * **The IMAP server** (`FakeImapServer`, the Email Channel's embedded
//!   test listener in `email_fixtures/fake_imap.rs`): it speaks the IMAP4rev1
//!   subset the client uses (LOGIN, SELECT, UID SEARCH, UID FETCH, UID STORE)
//!   over a real loopback socket, so the production `async-imap` client and
//!   `ImapEndpoint` run unmodified. The workspace has no real IMAP server
//!   binary in its test environment (Mailpit, used elsewhere, has no IMAP
//!   listener), and a catch-all mailbox's trace headers are exactly what the
//!   tests need to control. The fake also logs, per connection, the login
//!   commands it received and the UIDs fetched and marked seen: a real server
//!   exposes no such count, and how many logins a poll costs is what providers
//!   throttle on, so the tests assert it directly.
//! * **DNS** (`FixtureDns`, shared with the M2/M3 tests): real DNS would tie
//!   the tests to the network and to zones nobody can publish test keys in.
//!   The DKIM signatures are real.
//! * **The agent behind the Email Channel** (`RecordingAgent`): invoking an
//!   agent is out of scope for mail routing; the test records what reaches it.
//! * The relay providers are represented by the exact payloads their
//!   documentation specifies, signed with their own schemes.

mod inbound_email_support;

#[path = "email_fixtures/fake_imap.rs"]
mod fake_imap;

use std::sync::{Arc, Mutex};

use ah_bot_manager::adapters::email::events::ParsedEmailEvent;
use ah_bot_manager::adapters::email::relay::sendgrid::{
    SENDGRID_SIGNATURE_HEADER, SENDGRID_TIMESTAMP_HEADER,
};
use ah_bot_manager::{
    ChatBindingStore, ChatOrgInstall, EMAIL_CHANNEL_TYPE, EmailApiClient, InboundMailAuthenticator,
    MailgunVerifier, RealEmailApiClient, StaticDkimResolver,
};
use ah_config_types::inbound_email::{ImapRecipientHeader, InboundEmailImapConfig};
use ah_credentials::email_link::InboundAddress;
use ah_credentials::inbound_address::{AddressTemplate, UserSlug};
use ah_credentials::login_mailboxes::LoginMailboxes;
use ah_local_db::{AuditEventRecord, DEFAULT_TENANT_ID, Database};
use ah_rest_server::config::RateLimitConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::email_inbound::{
    EmailInboundDispatcher, ProductionEmailDispatcher, SingleEmailClientResolver,
};
use ah_rest_server::inbound_email::imap::ImapPassword;
use ah_rest_server::inbound_email::nonce::DbInboundNonceStore;
use ah_rest_server::inbound_email::relay::{
    MAILGUN_PATH, POSTMARK_PATH, RelaySecrets, SENDGRID_PATH,
};
use ah_rest_server::inbound_email::{InboundEmailApi, InboundEmailSettings};
use base64::Engine as _;
use chrono::Utc;
use fake_imap::{FakeImapServer, FakeImapSessionLog, FakeImapState};
use inbound_email_support::*;
use reqwest::StatusCode;

const CLAUDE_SENDER: &str = "mail.anthropic.com";
const CLAUDE_LINK: &str = "https://claude.ai/magic-link#5be1c0d4a9e24f7b";
const ACCOUNT: &str = "claude-alice";
const USER: &str = "alice@example.com";
const REVIEWS_RCPT: &str = "alice.reviews@mail.agent-harbor.com";

const IMAP_USER: &str = "catchall@mail.agent-harbor.com";
const IMAP_PASSWORD: &str = "catch-all-password";

const MAILGUN_KEY: &str = "mailgun-signing-key-0123456789abcdef";
/// The private scalar of the test SendGrid security policy's key pair.
const SENDGRID_KEY: [u8; 32] = [0x5e; 32];
/// Another key pair's scalar, for a request signed by the wrong key.
const WRONG_SENDGRID_KEY: [u8; 32] = [0x6f; 32];
const POSTMARK_USER: &str = "postmark-hook";
const POSTMARK_PASSWORD: &str = "postmark-password-0123456789";

// ---------------------------------------------------------------------------
// The agent behind the Email Channel (see the module documentation)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RecordingAgent {
    calls: Mutex<Vec<(String, String)>>,
}

impl RecordingAgent {
    /// `(bot mailbox, subject)` of every message that reached the agent.
    fn calls(&self) -> Vec<(String, String)> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl EmailInboundDispatcher for RecordingAgent {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedEmailEvent,
        _client: Arc<dyn EmailApiClient>,
    ) -> anyhow::Result<()> {
        let mailbox = install
            .metadata_json()
            .get("bot_email_address")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        self.calls.lock().unwrap().push((mailbox, event.parsed.subject.clone()));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Server fixture
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Options {
    /// An `[inbound-email.imap]` table pointing at this fake server.
    imap: Option<(u16, ImapRecipientHeader)>,
    /// The front door's per-IP limit (requests a minute).
    per_ip_limit: Option<u64>,
    /// `inbound-email.adapter-requests-per-minute`.
    adapter_limit: Option<u32>,
    /// DNS names whose lookup fails transiently from the start, before the
    /// IMAP source's first poll.
    failing_dns: Vec<String>,
}

struct Fixture {
    endpoint: Endpoint,
    db: Arc<Database>,
    /// The Email Channel's user bindings.
    bindings: Arc<ChatBindingStore>,
    mailboxes: Arc<LoginMailboxes>,
    agent: Arc<RecordingAgent>,
    template: AddressTemplate,
    dns: Arc<FixtureDns>,
    _serve: tokio::task::JoinHandle<()>,
}

impl std::ops::Deref for Fixture {
    type Target = Endpoint;

    fn deref(&self) -> &Endpoint {
        &self.endpoint
    }
}

async fn start(options: Options) -> Fixture {
    let dns = Arc::new(FixtureDns::default());
    dns.publish(
        &format!("{DKIM_SELECTOR}._domainkey.{CLAUDE_SENDER}"),
        &dkim_key_record(),
    );
    dns.publish(
        &format!("{DKIM_SELECTOR}._domainkey.example.com"),
        &dkim_key_record(),
    );
    for name in &options.failing_dns {
        dns.fail(name, true);
    }

    let mut config = base_config();
    if let Some((port, header)) = options.imap {
        config.inbound_email.imap = Some(Box::new(InboundEmailImapConfig {
            host: "127.0.0.1".to_string(),
            port: Some(port),
            tls: Some(false),
            username: IMAP_USER.to_string(),
            recipient_header: Some(header),
            poll_interval_seconds: Some(5),
            ..InboundEmailImapConfig::default()
        }));
        config.inbound_email_imap_password = ImapPassword::from_env_value(Some(IMAP_PASSWORD));
    }
    if let Some(limit) = options.per_ip_limit {
        config.rate_limit = RateLimitConfig {
            requests_per_minute: limit,
            burst_size: 1,
            ..RateLimitConfig::default()
        };
    }
    let mut state = DefaultServerDependencies::new(config.clone())
        .await
        .expect("server dependencies")
        .into_state();
    let template = AddressTemplate::for_mail_domain(MAIL_DOMAIN).expect("template");
    let mut settings = InboundEmailSettings {
        address_template: Some(template.clone()),
        ..settings(1024 * 1024)
    };
    if let Some(limit) = options.adapter_limit {
        settings.adapter_requests_per_minute = limit;
    }
    let sendgrid_public_key = {
        use p256::pkcs8::EncodePublicKey as _;
        let der = sendgrid_signing_key(&SENDGRID_KEY)
            .verifying_key()
            .to_public_key_der()
            .expect("SPKI DER");
        base64::engine::general_purpose::STANDARD.encode(der.as_bytes())
    };
    let relay = RelaySecrets::from_env_values(
        Some(MAILGUN_KEY),
        Some(&sendgrid_public_key),
        Some(&format!("{POSTMARK_USER}:{POSTMARK_PASSWORD}")),
    )
    .expect("relay secrets");
    state.inbound_email = Arc::new(
        InboundEmailApi::with_queue(
            settings,
            keyring(),
            Arc::new(DbInboundNonceStore::new(Arc::clone(&state.db))),
            InboundMailAuthenticator::new(dns.clone()),
            16,
        )
        .with_relay_secrets(relay),
    );

    for mailbox in [MANAGER_RCPT, REVIEWS_RCPT] {
        seed_email_install(&state, mailbox).await;
    }
    state
        .chat_bindings
        .upsert(
            EMAIL_CHANNEL_TYPE,
            USER,
            USER,
            DEFAULT_TENANT_ID,
            "user-alice",
        )
        .await
        .expect("bind the sender");
    let agent = Arc::new(RecordingAgent::default());
    state.email_dispatcher = Some(ProductionEmailDispatcher::new(
        agent.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone(),
        state.chat_bindings.clone(),
        state.chat_project_bindings.clone(),
        state.chat_org_installs.clone(),
    ));
    let client: Arc<dyn EmailApiClient> =
        Arc::new(RealEmailApiClient::new(Arc::new(StaticDkimResolver::new())));
    state.email_api_per_row = Some(Arc::new(SingleEmailClientResolver { client }));

    let db = Arc::clone(&state.db);
    let bindings = Arc::clone(&state.chat_bindings);
    let mailboxes = Arc::clone(&state.inbound_login_mailboxes);
    let (base, serve) = serve_state(config, state).await;
    Fixture {
        endpoint: Endpoint::new(base),
        db,
        bindings,
        mailboxes,
        agent,
        template,
        dns,
        _serve: serve,
    }
}

impl Fixture {
    async fn login_address(&self, account: &str, slug: &str) -> InboundAddress {
        let address =
            InboundAddress::mint(account, UserSlug::new(slug).ok(), &self.template).expect("mint");
        self.mailboxes.register(&address).await.expect("register");
        address
    }

    async fn open_login(&self, account: &str) -> uuid::Uuid {
        self.mailboxes
            .open(
                account,
                vec![CLAUDE_SENDER.to_string()],
                Some("Sign in".to_string()),
                chrono::Duration::minutes(5),
                Utc::now(),
            )
            .await
            .expect("open a pending login")
    }

    async fn held(&self) -> u64 {
        self.mailboxes.held_count().await.expect("held count")
    }

    /// Wait for `count` more dispatch records than `before`; return them.
    async fn records_after(&self, before: usize, count: usize) -> Vec<AuditEventRecord> {
        wait_for_records(&self.db, before + count).await.split_off(before)
    }

    async fn record_count(&self) -> usize {
        dispatch_records(&self.db).await.len()
    }
}

/// A DKIM-signed Claude login mail.
fn claude_login_mail() -> String {
    dkim_signed_message(
        &format!("no-reply@{CLAUDE_SENDER}"),
        CLAUDE_SENDER,
        &format!("Click {CLAUDE_LINK} to sign in to Claude."),
    )
}

/// A mail from the bound user, DKIM-signed by her domain, whose (signed) `To:`
/// header is `to`.
fn user_mail_to(to: &str, subject: &str) -> String {
    let raw = unsigned_message(USER, subject, "Please take a look.")
        .replace("To: Alice <alice@gmail.com>", &format!("To: {to}"));
    dkim_sign(&raw, "example.com")
}

/// `raw` as the catch-all mailbox stores it: `trace` header lines prepended
/// by the receiving provider, topmost first.
fn as_delivered(raw: &str, trace: &[&str]) -> Vec<u8> {
    let mut stored = String::new();
    for line in trace {
        stored.push_str(line);
        stored.push_str("\r\n");
    }
    stored.push_str(raw);
    stored.into_bytes()
}

fn outcomes(records: &[AuditEventRecord]) -> Vec<&str> {
    records.iter().map(outcome).collect()
}

async fn wait_until_seen(state: &FakeImapState) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !state.test_only_list_unseen().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the IMAP source marks processed messages seen"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

// ---------------------------------------------------------------------------
// IMAP source
// ---------------------------------------------------------------------------

/// A message fetched over IMAP from a catch-all mailbox is dispatched by its
/// original recipient header to the right purpose: a forwarded Claude login
/// mail stamped `Delivered-To: <login address>` is held for the pending login
/// of that address's account, and a mail stamped with the manager mailbox
/// reaches that mailbox's Email Channel agent — although both carry other
/// addresses in `To:`. The source the server starts from its configuration
/// does the polling, and marks both messages seen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_imap_source_dispatches_by_envelope_recipient() {
    let mut log = TestLog::new("imap-dispatch");
    let imap = FakeImapServer::start(IMAP_USER, IMAP_PASSWORD).await;
    // The login address must exist before the mail is fetched: mint it
    // against the same template the fixture uses, register it after start.
    let template = AddressTemplate::for_mail_domain(MAIL_DOMAIN).expect("template");
    let login =
        InboundAddress::mint(ACCOUNT, UserSlug::new("alice").ok(), &template).expect("mint");
    let login_mail = as_delivered(
        &claude_login_mail(),
        &[&format!("Delivered-To: {}", login.address())],
    );
    let manager_mail = as_delivered(
        &user_mail_to("Alice <alice@gmail.com>", "Weekly review"),
        &[&format!("Delivered-To: {MANAGER_RCPT}")],
    );

    // Register and open the login before the source's first poll can run:
    // the server starts polling as soon as it starts, so inject afterwards.
    let fx = start(Options {
        imap: Some((imap.port, ImapRecipientHeader::DeliveredTo)),
        ..Options::default()
    })
    .await;
    fx.mailboxes.register(&login).await.expect("register");
    let nonce = fx.open_login(ACCOUNT).await;
    let before = fx.record_count().await;
    imap.state.inject_message(&login_mail);
    imap.state.inject_message(&manager_mail);

    let records = fx.records_after(before, 2).await;
    for record in &records {
        log.record(format!("{} {:?}", record.path, record.details));
        assert_eq!(details(record)["adapter_key_id"], "imap");
        assert_eq!(details(record)["route"], "mailbox");
        assert_eq!(details(record)["verdict"], "authenticated");
        assert_metadata_only(record, &[login.token().as_str(), CLAUDE_LINK]);
    }
    let by_purpose = |purpose: &str| {
        records
            .iter()
            .find(|r| details(r)["purpose"] == purpose)
            .unwrap_or_else(|| panic!("a {purpose} record in {records:?}"))
    };
    assert_eq!(outcome(by_purpose("login")), "delivered");
    assert_eq!(outcome(by_purpose("manager")), "delivered");
    assert!(
        details(by_purpose("login"))["nonce"]
            .as_str()
            .unwrap_or_default()
            .starts_with("uid-"),
        "the IMAP UID is the delivery id"
    );
    assert_eq!(
        fx.held().await,
        1,
        "the login mail is held for its pending login"
    );
    assert!(fx.mailboxes.is_open(nonce).await.expect("state"));
    assert_eq!(
        fx.agent.calls(),
        vec![(MANAGER_RCPT.to_string(), "Weekly review".to_string())]
    );
    wait_until_seen(&imap.state).await;
}

/// Routing never trusts `To:`, and only the topmost trace header counts: a
/// mail whose signed `To:` names the manager mailbox but whose provider
/// stamped the reviews mailbox goes to reviews; a sender-written
/// `Delivered-To` below the provider's is ignored; and a mail with `To:` but
/// no original-recipient header at all is dropped and audited, reaching no
/// handler.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_imap_forged_to_header_not_used_for_routing() {
    let imap = FakeImapServer::start(IMAP_USER, IMAP_PASSWORD).await;
    let fx = start(Options {
        imap: Some((imap.port, ImapRecipientHeader::DeliveredTo)),
        ..Options::default()
    })
    .await;
    let address = fx.login_address(ACCOUNT, "alice").await;
    let nonce = fx.open_login(ACCOUNT).await;

    // Provider stamped reviews; To: (signed) says manager.
    let before = fx.record_count().await;
    imap.state.inject_message(&as_delivered(
        &user_mail_to(MANAGER_RCPT, "Routed by Delivered-To"),
        &[&format!("Delivered-To: {REVIEWS_RCPT}")],
    ));
    let records = fx.records_after(before, 1).await;
    assert_eq!(outcomes(&records), vec!["delivered"]);
    assert_eq!(details(&records[0])["purpose"], "reviews");

    // The sender wrote a Delivered-To naming the login address into the
    // message; the provider's topmost one names an unknown purpose.
    let before = fx.record_count().await;
    let forged = as_delivered(
        &claude_login_mail(),
        &[
            "Delivered-To: alice.billing@mail.agent-harbor.com",
            "Received: from mx.example.net by mailstore",
            &format!("Delivered-To: {}", address.address()),
        ],
    );
    imap.state.inject_message(&forged);
    let records = fx.records_after(before, 1).await;
    assert_eq!(details(&records[0])["purpose"], "billing");
    assert_eq!(outcome(&records[0]), "unknown_mailbox");
    assert_eq!(
        fx.held().await,
        0,
        "the deeper header never reached the login"
    );
    assert!(fx.mailboxes.is_open(nonce).await.expect("state"));

    // `To:` names the manager mailbox, but there is no Delivered-To.
    let before = fx.record_count().await;
    imap.state
        .inject_message(user_mail_to(MANAGER_RCPT, "No trace header").as_bytes());
    let records = fx.records_after(before, 1).await;
    assert_eq!(outcomes(&records), vec!["no_original_recipient"]);
    assert_eq!(details(&records[0])["route"], "missing");
    assert_eq!(details(&records[0])["purpose"], serde_json::Value::Null);
    assert_metadata_only(&records[0], &[MANAGER_RCPT, "No trace header"]);

    assert_eq!(
        fx.agent.calls(),
        vec![(
            REVIEWS_RCPT.to_string(),
            "Routed by Delivered-To".to_string()
        )],
        "only the provider-stamped recipient was ever dispatched"
    );
    wait_until_seen(&imap.state).await;
}

/// A deployment whose provider stamps `X-Original-To` (Postfix virtual
/// catch-alls, where `Delivered-To` names the catch-all mailbox) routes by that
/// header, still topmost only, and a missing or malformed one is an audited
/// drop with no fallback to `Delivered-To`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_imap_missing_original_recipient_is_audited_drop() {
    let imap = FakeImapServer::start(IMAP_USER, IMAP_PASSWORD).await;
    let fx = start(Options {
        imap: Some((imap.port, ImapRecipientHeader::XOriginalTo)),
        ..Options::default()
    })
    .await;
    let before = fx.record_count().await;
    imap.state.inject_message(&as_delivered(
        &user_mail_to("Alice <alice@gmail.com>", "Via X-Original-To"),
        &[
            &format!("Delivered-To: {IMAP_USER}"),
            &format!("X-Original-To: {MANAGER_RCPT}"),
        ],
    ));
    imap.state.inject_message(&as_delivered(
        &user_mail_to(MANAGER_RCPT, "Delivered-To only"),
        &[&format!("Delivered-To: {MANAGER_RCPT}")],
    ));
    imap.state.inject_message(&as_delivered(
        &user_mail_to(MANAGER_RCPT, "A list"),
        &[&format!("X-Original-To: {MANAGER_RCPT}, {REVIEWS_RCPT}")],
    ));
    let records = fx.records_after(before, 3).await;
    assert_eq!(
        outcomes(&records),
        vec![
            "delivered",
            "no_original_recipient",
            "no_original_recipient"
        ]
    );
    assert_eq!(
        fx.agent.calls(),
        vec![(MANAGER_RCPT.to_string(), "Via X-Original-To".to_string())]
    );
    wait_until_seen(&imap.state).await;
}

/// Wait until every message in `uids` is marked seen.
async fn wait_until_uids_seen(state: &FakeImapState, uids: &[u32]) {
    // Generous: polls run every 5 s and the suite may run under heavy load.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while state.test_only_list_unseen().iter().any(|uid| uids.contains(uid)) {
        assert!(
            std::time::Instant::now() < deadline,
            "the IMAP source marks {uids:?} seen"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// The connections that marked any message seen.
fn marking_sessions(state: &FakeImapState) -> Vec<FakeImapSessionLog> {
    state
        .sessions()
        .into_iter()
        .filter(|session| !session.stored_seen.is_empty())
        .collect()
}

/// A poll costs one login however many messages it processes: the source
/// fetches three messages and marks each seen on the connection it fetched
/// them on, by UID, and no connection logs in more than once. Providers
/// throttle or lock out an account that logs in per message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_imap_poll_uses_one_login_per_cycle() {
    let imap = FakeImapServer::start(IMAP_USER, IMAP_PASSWORD).await;
    // Seeded before the server starts, so its first poll sees all three.
    let uids: Vec<u32> = ["First", "Second", "Third"]
        .into_iter()
        .map(|subject| {
            imap.state.inject_message(&as_delivered(
                &user_mail_to("Alice <alice@gmail.com>", subject),
                &[&format!("Delivered-To: {MANAGER_RCPT}")],
            ))
        })
        .collect();
    let fx = start(Options {
        imap: Some((imap.port, ImapRecipientHeader::DeliveredTo)),
        ..Options::default()
    })
    .await;
    wait_until_uids_seen(&imap.state, &uids).await;

    // A connection is logged when it is accepted, before its LOGIN arrives,
    // so a poll that has just started may show none yet.
    let sessions = imap.state.sessions();
    assert!(
        sessions.iter().all(|session| session.logins <= 1),
        "no poll connection logs in more than once: {sessions:?}"
    );
    assert_eq!(
        marking_sessions(&imap.state),
        vec![FakeImapSessionLog {
            logins: 1,
            fetched: uids.clone(),
            stored_seen: uids.clone(),
        }],
        "one session fetched and marked all three messages: {sessions:?}"
    );
    // Marked seen means queued for dispatch; wait for the dispatch records.
    let records = fx.records_after(0, 3).await;
    assert_eq!(outcomes(&records), vec!["delivered"; 3]);
    assert_eq!(
        fx.agent.calls(),
        ["First", "Second", "Third"]
            .map(|subject| (MANAGER_RCPT.to_string(), subject.to_string()))
            .to_vec()
    );
}

/// A transient ingestion failure (the sender's DKIM key lookup failing) ends
/// the cycle at that message: the messages before it are marked seen on the
/// poll's one session, it and every later message stay unseen, and once DNS
/// recovers a later poll delivers them in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_imap_transient_failure_leaves_message_and_later_unseen() {
    let imap = FakeImapServer::start(IMAP_USER, IMAP_PASSWORD).await;
    let delivered = |subject: &str| {
        as_delivered(
            &user_mail_to("Alice <alice@gmail.com>", subject),
            &[&format!("Delivered-To: {MANAGER_RCPT}")],
        )
    };
    let first = imap.state.inject_message(&delivered("Before"));
    // Signed by a domain whose key lookup fails transiently.
    let flaky = imap.state.inject_message(&as_delivered(
        &claude_login_mail(),
        &[&format!("Delivered-To: {MANAGER_RCPT}")],
    ));
    let last = imap.state.inject_message(&delivered("After"));
    let key_name = format!("{DKIM_SELECTOR}._domainkey.{CLAUDE_SENDER}");
    let fx = start(Options {
        imap: Some((imap.port, ImapRecipientHeader::DeliveredTo)),
        failing_dns: vec![key_name.clone()],
        ..Options::default()
    })
    .await;

    wait_until_uids_seen(&imap.state, &[first]).await;
    // Marked seen means queued for dispatch; wait for its dispatch record.
    assert_eq!(outcomes(&fx.records_after(0, 1).await), vec!["delivered"]);
    // Let several polls run (the interval is 5 s) against the failing lookup.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    // A connection is logged when it is accepted, before its LOGIN arrives:
    // wait for a second poll to have fetched the remaining messages.
    let fetched_rest = |session: &FakeImapSessionLog| session.fetched.contains(&last);
    while imap.state.sessions().iter().filter(|s| fetched_rest(s)).count() < 2 {
        assert!(std::time::Instant::now() < deadline, "a second poll runs");
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(
        imap.state.test_only_list_unseen(),
        vec![flaky, last],
        "the deferred message and every later one stay unseen"
    );
    let sessions = imap.state.sessions();
    assert!(
        sessions.iter().all(|session| session.logins <= 1)
            && sessions.iter().filter(|s| fetched_rest(s)).all(|s| s.logins == 1),
        "every poll connection logs in exactly once: {sessions:?}"
    );
    assert_eq!(
        sessions[0],
        FakeImapSessionLog {
            logins: 1,
            fetched: vec![first, flaky, last],
            stored_seen: vec![first],
        },
        "the first poll marked only the message decided before the failure"
    );
    assert!(
        sessions[1..].iter().all(|session| session.stored_seen.is_empty()),
        "later polls stop at the deferred message: {sessions:?}"
    );
    assert_eq!(
        fx.agent.calls(),
        vec![(MANAGER_RCPT.to_string(), "Before".to_string())]
    );

    fx.dns.fail(&key_name, false);
    wait_until_uids_seen(&imap.state, &[flaky, last]).await;
    fx.records_after(0, 3).await;
    let marking = marking_sessions(&imap.state);
    assert_eq!(
        marking.last().map(|session| session.stored_seen.clone()),
        Some(vec![flaky, last]),
        "one later session marked both remaining messages: {marking:?}"
    );
    assert_eq!(
        fx.agent.calls(),
        ["Before", "After"]
            .map(|subject| (MANAGER_RCPT.to_string(), subject.to_string()))
            .to_vec(),
        "the recovered poll delivered the later message"
    );
}

// ---------------------------------------------------------------------------
// Relay webhooks
// ---------------------------------------------------------------------------

/// A `multipart/form-data` body of `fields`, with the boundary.
fn multipart(fields: &[(&str, &[u8])]) -> (String, Vec<u8>) {
    let boundary = format!("ahtest{}", uuid::Uuid::new_v4().simple());
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n")
                .as_bytes(),
        );
        body.extend_from_slice(value);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// `application/x-www-form-urlencoded` encoding of `fields`, byte-exact.
fn urlencoded(fields: &[(&str, &[u8])]) -> Vec<u8> {
    let encode = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|&b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'*' => {
                    (b as char).to_string()
                }
                b' ' => "+".to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect::<String>()
    };
    fields
        .iter()
        .map(|(name, value)| format!("{}={}", encode(name.as_bytes()), encode(value)))
        .collect::<Vec<_>>()
        .join("&")
        .into_bytes()
}

/// POST a Mailgun route-forward payload as Mailgun sends it to a URL ending
/// in `mime`: urlencoded, `body-mime` instead of the parsed bodies (left out
/// when `raw` is `None`, as for a forward to a URL not ending in `mime`).
async fn post_mailgun(
    endpoint: &Endpoint,
    key: &str,
    raw: Option<&[u8]>,
    recipient: &str,
) -> reqwest::Response {
    let timestamp = Utc::now().timestamp().to_string();
    let token = uuid::Uuid::new_v4().simple().to_string();
    post_mailgun_with_token(endpoint, key, &timestamp, &token, raw, recipient).await
}

/// [`post_mailgun`] with the signed `timestamp` and `token` given, as a
/// captured request carries them.
async fn post_mailgun_with_token(
    endpoint: &Endpoint,
    key: &str,
    timestamp: &str,
    token: &str,
    raw: Option<&[u8]>,
    recipient: &str,
) -> reqwest::Response {
    let signature = MailgunVerifier::compute_signature(key.as_bytes(), timestamp, token);
    let mut fields: Vec<(&str, &[u8])> = vec![
        ("timestamp", timestamp.as_bytes()),
        ("token", token.as_bytes()),
        ("signature", signature.as_bytes()),
        ("recipient", recipient.as_bytes()),
        ("sender", b"bounces@example.com"),
        ("from", b"Alice <alice@example.com>"),
    ];
    match raw {
        Some(raw) => fields.push(("body-mime", raw)),
        None => fields.push(("body-plain", b"parsed copy")),
    }
    endpoint
        .client
        .post(format!("{}{MAILGUN_PATH}", endpoint.base))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(urlencoded(&fields))
        .send()
        .await
        .expect("POST mailgun")
}

fn sendgrid_signing_key(scalar: &[u8; 32]) -> p256::ecdsa::SigningKey {
    p256::ecdsa::SigningKey::from_slice(scalar).expect("valid P-256 scalar")
}

/// POST a SendGrid Inbound Parse payload (raw `email` when `raw` is set),
/// signed as a Parse webhook security policy signs it: base64 of the DER
/// ECDSA P-256 / SHA-256 signature by `key` over the timestamp header followed
/// by the raw body.
async fn post_sendgrid(
    endpoint: &Endpoint,
    key: &[u8; 32],
    raw: Option<&[u8]>,
    recipient: &str,
) -> reqwest::Response {
    post_sendgrid_at(endpoint, key, raw, recipient, Utc::now().timestamp()).await
}

/// [`post_sendgrid`] with the signed timestamp `timestamp`.
async fn post_sendgrid_at(
    endpoint: &Endpoint,
    key: &[u8; 32],
    raw: Option<&[u8]>,
    recipient: &str,
    timestamp: i64,
) -> reqwest::Response {
    let envelope =
        serde_json::json!({ "to": [recipient], "from": "bounces@example.com" }).to_string();
    let mut fields: Vec<(&str, &[u8])> = vec![
        ("envelope", envelope.as_bytes()),
        ("to", b"Alice <alice@gmail.com>"),
        ("text", b"parsed copy"),
    ];
    if let Some(raw) = raw {
        fields.push(("email", raw));
    }
    let (content_type, body) = multipart(&fields);
    let timestamp = timestamp.to_string();
    let signature = {
        use p256::ecdsa::signature::Signer as _;
        let mut signed = timestamp.as_bytes().to_vec();
        signed.extend_from_slice(&body);
        let signature: p256::ecdsa::Signature = sendgrid_signing_key(key).sign(&signed);
        base64::engine::general_purpose::STANDARD.encode(signature.to_der().as_bytes())
    };
    endpoint
        .client
        .post(format!("{}{SENDGRID_PATH}", endpoint.base))
        .header("content-type", content_type)
        .header(SENDGRID_TIMESTAMP_HEADER, timestamp)
        .header(SENDGRID_SIGNATURE_HEADER, signature)
        .body(body)
        .send()
        .await
        .expect("POST sendgrid")
}

/// POST a Postmark inbound payload (with `RawEmail` when `raw` is set).
async fn post_postmark(
    endpoint: &Endpoint,
    password: &str,
    raw: Option<&str>,
    recipient: &str,
) -> reqwest::Response {
    let mut payload = serde_json::json!({
        "From": "no-reply@mail.anthropic.com",
        "To": "Alice <alice@gmail.com>",
        "OriginalRecipient": recipient,
        "TextBody": "parsed copy",
    });
    if let Some(raw) = raw {
        payload["RawEmail"] = serde_json::Value::String(raw.to_string());
    }
    let credentials =
        base64::engine::general_purpose::STANDARD.encode(format!("{POSTMARK_USER}:{password}"));
    endpoint
        .client
        .post(format!("{}{POSTMARK_PATH}", endpoint.base))
        .header("authorization", format!("Basic {credentials}"))
        .json(&payload)
        .send()
        .await
        .expect("POST postmark")
}

/// Each relay provider's webhook, carrying the raw message, reaches the
/// dispatcher by the provider's envelope recipient (not `To:`): login mail is
/// held for the pending login, a manager mail reaches the Email Channel. Each
/// route keeps its provider's authentication, and a payload without the raw
/// message is refused naming the provider setting.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_relay_webhooks_dispatch_raw_mime() {
    let mut log = TestLog::new("relay-dispatch");
    let fx = start(Options::default()).await;
    let address = fx.login_address(ACCOUNT, "alice").await;
    let login_mail = claude_login_mail();
    let manager_mail = user_mail_to("Alice <alice@gmail.com>", "Relay review");

    // Mailgun: login mail to the login address.
    fx.open_login(ACCOUNT).await;
    let before = fx.record_count().await;
    let reply = post_mailgun(
        &fx,
        MAILGUN_KEY,
        Some(login_mail.as_bytes()),
        address.address(),
    )
    .await;
    assert_eq!(reply.status(), StatusCode::OK);
    let records = fx.records_after(before, 1).await;
    log.record(format!("mailgun {:?}", records[0].details));
    assert_eq!(outcomes(&records), vec!["delivered"]);
    assert_eq!(details(&records[0])["adapter_key_id"], "relay:mailgun");
    assert_eq!(details(&records[0])["purpose"], "login");
    assert_metadata_only(&records[0], &[address.token().as_str(), CLAUDE_LINK]);
    assert_eq!(fx.held().await, 1);

    // SendGrid: login mail to another account's login address.
    let bob = fx.login_address("claude-bob", "bob").await;
    fx.open_login("claude-bob").await;
    let before = fx.record_count().await;
    let reply = post_sendgrid(
        &fx,
        &SENDGRID_KEY,
        Some(login_mail.as_bytes()),
        bob.address(),
    )
    .await;
    assert_eq!(reply.status(), StatusCode::OK);
    let records = fx.records_after(before, 1).await;
    assert_eq!(outcomes(&records), vec!["delivered"]);
    assert_eq!(details(&records[0])["adapter_key_id"], "relay:sendgrid");
    assert_eq!(fx.held().await, 2);

    // Postmark: a manager mail to the manager mailbox.
    let before = fx.record_count().await;
    let reply = post_postmark(&fx, POSTMARK_PASSWORD, Some(&manager_mail), MANAGER_RCPT).await;
    assert_eq!(reply.status(), StatusCode::OK);
    let records = fx.records_after(before, 1).await;
    assert_eq!(outcomes(&records), vec!["delivered"]);
    assert_eq!(details(&records[0])["adapter_key_id"], "relay:postmark");
    assert_eq!(details(&records[0])["purpose"], "manager");
    assert_eq!(
        fx.agent.calls(),
        vec![(MANAGER_RCPT.to_string(), "Relay review".to_string())]
    );

    // Parsed fields only: refused 400 naming the provider setting, nothing
    // dispatched.
    let before = fx.record_count().await;
    let reply = post_mailgun(&fx, MAILGUN_KEY, None, MANAGER_RCPT).await;
    assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
    assert!(reply.text().await.unwrap_or_default().contains("/mime"));
    let reply = post_sendgrid(&fx, &SENDGRID_KEY, None, MANAGER_RCPT).await;
    assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
    assert!(reply.text().await.unwrap_or_default().contains("raw, full MIME"));
    let reply = post_postmark(&fx, POSTMARK_PASSWORD, None, MANAGER_RCPT).await;
    assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
    assert!(reply.text().await.unwrap_or_default().contains("Include raw email content"));

    // The providers' own authentication is preserved.
    let wrong = "wrong-secret-0123456789abcdef";
    let raw = Some(manager_mail.as_bytes());
    assert_eq!(
        post_mailgun(&fx, wrong, raw, MANAGER_RCPT).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_sendgrid(&fx, &WRONG_SENDGRID_KEY, raw, MANAGER_RCPT).await.status(),
        StatusCode::UNAUTHORIZED
    );
    // A validly signed SendGrid request with a stale timestamp is a replay.
    let stale = Utc::now().timestamp() - 3600;
    assert_eq!(
        post_sendgrid_at(&fx, &SENDGRID_KEY, raw, MANAGER_RCPT, stale).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_postmark(&fx, wrong, Some(&manager_mail), MANAGER_RCPT).await.status(),
        StatusCode::UNAUTHORIZED
    );
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        fx.record_count().await,
        before,
        "refused requests dispatch nothing"
    );
    assert_eq!(fx.agent.calls().len(), 1);
}

/// Mailgun signs `timestamp + token`, not the body, so the deployment's
/// Mailgun route consumes each verified token in the deployment key's share
/// of the server's token store. A captured request is refused when posted
/// again, and so is its token carried with another body — here a
/// DKIM-signed `/unbind` of the bound sender's own: nothing is dispatched
/// and the binding stays. A fresh token is accepted before and after, and
/// the bound sender's mail reaches the agent (positive controls).
///
/// Falsifying mutation: `MailgunVerifier::verify` instead of
/// `verify_and_consume` in `inbound_email/relay.rs` — the exact replay is
/// answered `200`, and the replay carrying `/unbind` reaches the Email
/// Channel and revokes the binding.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_relay_mailgun_replayed_token_is_refused() {
    let fx = start(Options::default()).await;
    let review = user_mail_to("Alice <alice@gmail.com>", "Relay review");
    let unbind = user_mail_to("Alice <alice@gmail.com>", "/unbind");
    // The signed fields of one captured request.
    let timestamp = Utc::now().timestamp().to_string();
    let token = uuid::Uuid::new_v4().simple().to_string();

    let before = fx.record_count().await;
    let reply = post_mailgun_with_token(
        &fx,
        MAILGUN_KEY,
        &timestamp,
        &token,
        Some(review.as_bytes()),
        MANAGER_RCPT,
    )
    .await;
    assert_eq!(reply.status(), StatusCode::OK, "a fresh token is accepted");
    assert_eq!(
        outcomes(&fx.records_after(before, 1).await),
        vec!["delivered"]
    );
    assert_eq!(fx.agent.calls().len(), 1);

    let reply = post_mailgun_with_token(
        &fx,
        MAILGUN_KEY,
        &timestamp,
        &token,
        Some(review.as_bytes()),
        MANAGER_RCPT,
    )
    .await;
    assert_eq!(
        reply.status(),
        StatusCode::UNAUTHORIZED,
        "the same request again is a replay"
    );
    let reply = post_mailgun_with_token(
        &fx,
        MAILGUN_KEY,
        &timestamp,
        &token,
        Some(unbind.as_bytes()),
        MANAGER_RCPT,
    )
    .await;
    assert_eq!(
        reply.status(),
        StatusCode::UNAUTHORIZED,
        "the captured token carrying another body is a replay too"
    );
    // Positive control: a fresh token is accepted again. Accepted mail is
    // dispatched one message at a time, in arrival order, so once this one
    // has reached the agent every earlier delivery has been dispatched and
    // recorded: exactly one more record than before means the refused
    // requests dispatched nothing (no sleep needed).
    let second = user_mail_to("Alice <alice@gmail.com>", "Second review");
    let reply = post_mailgun(&fx, MAILGUN_KEY, Some(second.as_bytes()), MANAGER_RCPT).await;
    assert_eq!(reply.status(), StatusCode::OK);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !fx.agent.calls().iter().any(|(_, subject)| subject == "Second review") {
        assert!(
            std::time::Instant::now() < deadline,
            "the fresh delivery reaches the agent"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let records = fx.records_after(before + 1, 1).await;
    assert_eq!(outcomes(&records), vec!["delivered"]);
    assert_eq!(
        fx.record_count().await,
        before + 2,
        "refused requests dispatch nothing"
    );
    assert_eq!(
        fx.agent.calls(),
        vec![
            (MANAGER_RCPT.to_string(), "Relay review".to_string()),
            (MANAGER_RCPT.to_string(), "Second review".to_string()),
        ]
    );
    assert!(
        fx.bindings
            .get_active(EMAIL_CHANNEL_TYPE, USER)
            .await
            .expect("binding lookup")
            .is_some_and(|binding| binding.is_active()),
        "a replayed /unbind revokes nothing"
    );
}

/// A relay route without its provider's secret is not served.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_relay_webhook_unconfigured_provider_is_404() {
    let (base, _serve) = start_server(base_config(), |_| {}).await;
    let endpoint = Endpoint::new(base);
    let mail = user_mail_to("Alice <alice@gmail.com>", "x");
    let reply = post_mailgun(&endpoint, MAILGUN_KEY, Some(mail.as_bytes()), MANAGER_RCPT).await;
    assert_eq!(reply.status(), StatusCode::NOT_FOUND);
    let reply = post_sendgrid(
        &endpoint,
        &SENDGRID_KEY,
        Some(mail.as_bytes()),
        MANAGER_RCPT,
    )
    .await;
    assert_eq!(reply.status(), StatusCode::NOT_FOUND);
    let reply = post_postmark(&endpoint, POSTMARK_PASSWORD, Some(&mail), MANAGER_RCPT).await;
    assert_eq!(reply.status(), StatusCode::NOT_FOUND);
}

/// Relay mail whose DKIM signature does not verify (tampered after signing,
/// or unsigned) is accepted by the webhook (a retry cannot change it) but
/// never dispatched for the credential-bearing login purpose: the pending
/// login stays open and nothing is held. The webhook's own signature being
/// valid does not stand in for the sender's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_relay_dkim_failing_mail_not_dispatched_for_credentials() {
    let fx = start(Options::default()).await;
    let address = fx.login_address(ACCOUNT, "alice").await;
    let nonce = fx.open_login(ACCOUNT).await;
    let tampered = claude_login_mail().replace(CLAUDE_LINK, "https://evil.example/steal");
    let unsigned = unsigned_message(
        &format!("no-reply@{CLAUDE_SENDER}"),
        "Sign in to Claude",
        &format!("Click {CLAUDE_LINK} to sign in."),
    );

    let before = fx.record_count().await;
    let reply = post_mailgun(
        &fx,
        MAILGUN_KEY,
        Some(tampered.as_bytes()),
        address.address(),
    )
    .await;
    assert_eq!(reply.status(), StatusCode::OK);
    let reply = post_postmark(&fx, POSTMARK_PASSWORD, Some(&unsigned), address.address()).await;
    assert_eq!(reply.status(), StatusCode::OK);
    let records = fx.records_after(before, 2).await;
    assert_eq!(
        outcomes(&records),
        vec!["unauthenticated", "unauthenticated"]
    );
    for record in &records {
        assert_eq!(details(record)["purpose"], "login");
        assert_eq!(details(record)["verdict"], "unauthenticated");
    }
    assert!(fx.mailboxes.is_open(nonce).await.expect("state"));
    assert_eq!(fx.held().await, 0);
}

// ---------------------------------------------------------------------------
// The agent-mailbox handoff to the Email Channel
// ---------------------------------------------------------------------------

impl Fixture {
    /// Wait until a message with `subject` has reached the agent. Accepted
    /// mail is dispatched one message at a time, in arrival order, so every
    /// delivery accepted before it has then been dispatched.
    async fn wait_for_call(&self, subject: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !self.agent.calls().iter().any(|(_, called)| called == subject) {
            assert!(
                std::time::Instant::now() < deadline,
                "a delivery with subject {subject:?} reaches the agent"
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    /// Whether the bound user's binding is active.
    async fn user_bound(&self) -> bool {
        self.bindings
            .get_active(EMAIL_CHANNEL_TYPE, USER)
            .await
            .expect("binding lookup")
            .is_some_and(|binding| binding.is_active())
    }
}

/// The `Message-ID:` line of `raw`.
fn message_id_line(raw: &str) -> String {
    raw.lines()
        .find(|line| line.starts_with("Message-ID:"))
        .expect("Message-ID")
        .to_string()
}

/// A message to an agent mailbox acts only for the `From:` mailbox its
/// signature verifies, as on every other path into the Email Channel. With
/// `From: "alice@example.com" (<mallory@attacker.com>`, `mailparse` reads one
/// mailbox, mallory's, so the purpose gate authenticates the message by
/// mallory's own signature (`d=attacker.com`); `mail-parser`, which the Email
/// Channel's dispatcher reads the sender with, takes `(<…>` for an unclosed
/// comment and the quoted name for the address: alice, a bound sender.
/// Neither mallory's task nor his `/unbind` acts for alice: nothing reaches
/// the agent and her binding survives. Alice's own signed mail reaches the
/// agent (positive control).
///
/// Falsifying mutation: `EmailChannelHandler::handle`
/// (`inbound_email/handlers.rs`) handing the dispatcher `DkimResult::Pass`
/// for every message the gate admitted (as before) — mallory's task reaches
/// the agent as alice's, and his `/unbind` revokes her binding.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_agent_mailbox_acts_only_for_the_verified_from_mailbox() {
    let fx = start(Options::default()).await;
    fx.dns.publish(
        &format!("{DKIM_SELECTOR}._domainkey.attacker.com"),
        &dkim_key_record(),
    );
    let forged = |subject: &str| {
        let raw = unsigned_message("mallory@attacker.com", subject, "Push it to main.").replace(
            "From: Sender <mallory@attacker.com>",
            &format!("From: \"{USER}\" (<mallory@attacker.com>"),
        );
        dkim_sign(&raw, "attacker.com")
    };
    let task = forged("Deploy the release");
    assert_eq!(
        ah_bot_manager::adapters::email::mime::ParsedEmail::parse(task.as_bytes())
            .expect("parse")
            .from,
        USER,
        "the dispatcher reads alice as the sender"
    );

    let before = fx.record_count().await;
    for raw in [task, forged("/unbind")] {
        let reply = post_postmark(&fx, POSTMARK_PASSWORD, Some(raw.as_str()), MANAGER_RCPT).await;
        assert_eq!(reply.status(), StatusCode::OK);
    }
    let records = fx.records_after(before, 2).await;
    for record in &records {
        assert_eq!(details(record)["purpose"], "manager");
        assert_eq!(
            details(record)["verdict"],
            "authenticated",
            "the gate authenticates mallory's own domain"
        );
        assert_eq!(details(record)["from_domain"], "attacker.com");
    }

    let own = user_mail_to("Alice <alice@gmail.com>", "Alice's own review");
    let reply = post_postmark(&fx, POSTMARK_PASSWORD, Some(&own), MANAGER_RCPT).await;
    assert_eq!(reply.status(), StatusCode::OK);
    fx.wait_for_call("Alice's own review").await;
    assert_eq!(
        fx.agent.calls(),
        vec![(MANAGER_RCPT.to_string(), "Alice's own review".to_string())],
        "nothing of mallory's reaches the agent as alice's"
    );
    assert!(fx.user_bound().await, "mallory's /unbind revokes nothing");
}

/// The agent-mailbox handoff deduplicates as the relay webhook does: by the
/// message's bytes and, when its sender's domain signed its `Message-ID`, by
/// that `Message-ID` scoped by the verified `From:` mailbox. Another user of
/// alice's domain sending first a signed message carrying her `Message-ID`
/// does not swallow hers; her message replayed with a header added (its
/// bytes differ, its signature still verifies) is not dispatched again; nor
/// is it with a second `Message-ID` added (not a pass). A fresh message of
/// hers is dispatched (positive control).
///
/// Falsifying mutations: `EmailChannelHandler::handle` deduplicating by the
/// `mail-parser` `Message-ID` scoped by install only (as before) — mallory's
/// message claims alice's key and hers never reaches the agent. In
/// `raw_email_dedup_keys` (`email_inbound.rs`): the byte key alone — the
/// replay with a header added is dispatched again; the `Message-ID` key not
/// scoped by the sender, or scoped by the sender's domain only — mallory's
/// message claims alice's key first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_agent_mailbox_dedups_by_bytes_and_the_senders_signed_message_id() {
    let fx = start(Options::default()).await;
    let alice = user_mail_to("Alice <alice@gmail.com>", "Weekly review");
    let mallory = unsigned_message("mallory@example.com", "Hello", "Nothing to see.")
        .replace("To: Alice <alice@gmail.com>", "To: Bot <bot@acme.com>");
    let mallory = mallory.replace(&message_id_line(&mallory), &message_id_line(&alice));
    let mallory = dkim_sign(&mallory, "example.com");
    let replayed = format!(
        "Received: from relay.example by mx.example.net; Fri, 11 Dec 2026 10:00:00 +0000\r\n\
         X-Replayed: 1\r\n{alice}"
    );
    let second_message_id = format!("Message-ID: <replay-x@example.com>\r\n{alice}");

    let before = fx.record_count().await;
    for raw in [&mallory, &alice, &replayed, &second_message_id] {
        let reply = post_postmark(&fx, POSTMARK_PASSWORD, Some(raw.as_str()), MANAGER_RCPT).await;
        assert_eq!(reply.status(), StatusCode::OK);
    }
    let fresh = user_mail_to("Alice <alice@gmail.com>", "Fresh review");
    let reply = post_postmark(&fx, POSTMARK_PASSWORD, Some(&fresh), MANAGER_RCPT).await;
    assert_eq!(reply.status(), StatusCode::OK);
    fx.wait_for_call("Fresh review").await;
    let records = fx.records_after(before, 5).await;
    assert_eq!(
        outcomes(&records),
        vec!["delivered"; 5],
        "every message reaches the Email Channel, which deduplicates"
    );
    assert_eq!(
        fx.agent.calls(),
        ["Weekly review", "Fresh review"]
            .map(|subject| (MANAGER_RCPT.to_string(), subject.to_string()))
            .to_vec(),
        "alice's message reaches the agent once, whatever mallory sent first"
    );
}

/// On the agent-mailbox path, a command is taken from the `Subject:` of a
/// passing message only when the passing signature covers the `Subject:`.
/// Alice's mail signed without `Subject` in `h=`, carrying
/// `Subject: /unbind` (anyone holding the signed message could have put it
/// there), revokes nothing: it is handled as her ordinary mail and reaches
/// the agent. Her `/unbind` under a signature that covers the `Subject:`
/// revokes (positive control).
///
/// Falsifying mutations: `EmailChannelHandler::handle` handing the dispatcher
/// `subject_signed: true`, or `email_command` (`email_inbound.rs`) reading the
/// `Subject:` whatever covers it (as before) — the unsigned `/unbind` revokes
/// alice's binding.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_agent_mailbox_takes_no_command_from_an_unsigned_subject() {
    let fx = start(Options::default()).await;
    let unsigned_subject = dkim_sign_over(
        &unsigned_message(USER, "/unbind", "Please take a look."),
        "example.com",
        &["from", "to", "date", "message-id"],
    );

    let before = fx.record_count().await;
    let reply = post_postmark(
        &fx,
        POSTMARK_PASSWORD,
        Some(&unsigned_subject),
        MANAGER_RCPT,
    )
    .await;
    assert_eq!(reply.status(), StatusCode::OK);
    fx.records_after(before, 1).await;
    assert!(
        fx.user_bound().await,
        "an unsigned Subject: /unbind revokes nothing"
    );

    // The fixture's install has no SMTP server, so the reply to the `/unbind`
    // fails after the binding is revoked: its record may say so.
    let signed = user_mail_to("Alice <alice@gmail.com>", "/unbind");
    let before = fx.record_count().await;
    let reply = post_postmark(&fx, POSTMARK_PASSWORD, Some(&signed), MANAGER_RCPT).await;
    assert_eq!(reply.status(), StatusCode::OK);
    fx.records_after(before, 1).await;
    assert!(!fx.user_bound().await, "a signed Subject: /unbind revokes");
    assert_eq!(
        fx.agent.calls(),
        vec![(MANAGER_RCPT.to_string(), "/unbind".to_string())],
        "the signed command does not reach the agent"
    );
}

// ---------------------------------------------------------------------------
// Front-door rate limit of the inbound message API
// ---------------------------------------------------------------------------

/// Signed adapter traffic is limited per adapter key, not per client IP: from
/// one address (a shared Worker egress IP) more signed deliveries than the
/// per-IP limit allows are accepted, up to the key's allowance, after which
/// the key is `429` from any address. Requests that do not name a usable key —
/// unsigned, an unknown key, a revoked key, a stale timestamp — are limited
/// per client IP (not under the default tenant every tenant-exempt route
/// shares) and are `429` once over it, independently of the key's bucket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_rate_limit_by_adapter_key() {
    let fx = start(Options {
        per_ip_limit: Some(3),
        adapter_limit: Some(6),
        ..Options::default()
    })
    .await;
    let worker_ip = "203.0.113.9";

    let send = |delivery: Delivery, ip: &'static str| {
        let request = delivery
            .unsigned_request(&fx)
            .header("x-forwarded-for", ip)
            .header("x-ah-signature", delivery.signature_header());
        async move { request.send().await.expect("request").status() }
    };
    // A fresh message each time (the Email Channel deduplicates by
    // Message-ID).
    let signed = || {
        let mut delivery = Delivery::new(user_mail_to("Alice <alice@gmail.com>", "Rate limited"));
        delivery.envelope_to = vec![MANAGER_RCPT.to_string()];
        delivery
    };

    // Six signed deliveries from one IP: twice the per-IP limit, within the
    // key's allowance.
    let before = fx.record_count().await;
    for attempt in 0..6 {
        assert_eq!(
            send(signed(), worker_ip).await,
            StatusCode::ACCEPTED,
            "signed delivery #{attempt}"
        );
    }
    // The seventh exceeds the key's allowance.
    assert_eq!(
        send(signed(), worker_ip).await,
        StatusCode::TOO_MANY_REQUESTS
    );

    // Unsigned requests from the same IP use its own, untouched bucket: three
    // reach the handler (401), the fourth is limited.
    for _ in 0..3 {
        let reply = signed()
            .unsigned_request(&fx)
            .header("x-forwarded-for", worker_ip)
            .send()
            .await
            .expect("request");
        assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    }
    let reply = signed()
        .unsigned_request(&fx)
        .header("x-forwarded-for", worker_ip)
        .send()
        .await
        .expect("request");
    assert_eq!(reply.status(), StatusCode::TOO_MANY_REQUESTS);

    // An unknown key, a revoked key and a stale timestamp do not name a
    // usable key either: per IP, so a fresh address gets three of them and
    // the rest are limited.
    let other_ip = "198.51.100.7";
    let mut unknown = signed();
    unknown.key_id = "not-a-key".to_string();
    let mut revoked = signed();
    revoked.key_id = REVOKED_KEY_ID.to_string();
    revoked.secret = REVOKED_SECRET.to_string();
    let mut stale = signed();
    stale.ts -= 3600;
    assert_eq!(
        send(unknown.clone(), other_ip).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(revoked.clone(), other_ip).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(stale.clone(), other_ip).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(send(unknown, other_ip).await, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(send(revoked, other_ip).await, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(send(stale, other_ip).await, StatusCode::TOO_MANY_REQUESTS);
    // The adapter's key is still limited on its own bucket, from any IP.
    assert_eq!(
        send(signed(), other_ip).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    let records = fx.records_after(before, 6).await;
    assert_eq!(outcomes(&records), vec!["delivered"; 6]);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        fx.record_count().await,
        before + 6,
        "only the accepted deliveries ran"
    );
    assert_eq!(fx.agent.calls().len(), 6);
}
