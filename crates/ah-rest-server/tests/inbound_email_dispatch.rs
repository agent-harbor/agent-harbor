// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inbound Email M3: purpose dispatch and the CM4 login-link bridge
//! (`specs/Communication-Channels.md` §"Inbound email: agent mailboxes",
//! `specs/Email-Login-Link-Forwarding.md`).
//!
//! Every test drives mail end to end through the real server: a signed
//! `POST /api/v1/inbound-email/messages` over loopback HTTP, the real request
//! verification and replay store, the real DKIM / DMARC verifier, the real
//! in-process queue, the dispatcher the server spawns at startup, and the
//! production purpose handlers — the login mailboxes in front of the
//! `email_link` correlation engine, and the Email Channel's own
//! `ProductionEmailDispatcher` (sender bindings, slash commands) for named
//! purposes. Outcomes are read back from the server's audit log.
//!
//! # Fakes
//!
//! * **DNS** (`FixtureDns`, shared with the M2 tests through
//!   `inbound_email_support`): real DNS would tie the tests to the network and
//!   to third-party zones nobody can publish test keys in. The DKIM signatures
//!   are real, including the body-length-limited one.
//! * **The agent behind the Email Channel** (`RecordingAgent`, the inner
//!   dispatcher of the real `ProductionEmailDispatcher`): invoking an agent is
//!   out of scope for mail routing, so the test records what reaches it, and
//!   fails on demand to prove a handler error costs only its own recipient.
//! * The Email Channel's API client is the production `RealEmailApiClient`
//!   over an empty DKIM resolver; nothing in these tests sends mail through it.

mod inbound_email_support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_bot_manager::adapters::email::DkimResult;
use ah_bot_manager::adapters::email::events::ParsedEmailEvent;
use ah_bot_manager::{
    ChatOrgInstall, CreateChannelParams, CreateOrgInstallParams, EMAIL_CHANNEL_TYPE,
    EmailApiClient, InboundMailAuthenticator, RealEmailApiClient, StaticDkimResolver,
};
use ah_credentials::email_link::{EmailLinkAuthenticator, InboundAddress, RecordingEmailLinkAudit};
use ah_credentials::inbound_address::{AddressTemplate, UserSlug};
use ah_credentials::login_mailboxes::LoginMailboxes;
use ah_credentials::two_factor::{AutonomyLevel, AutonomyPolicy, RecordingLoginRequestSink};
use ah_local_db::{
    AuditEventFilter, AuditEventRecord, AuditEventStore, AuditEventType, DEFAULT_TENANT_ID,
    Database, TenantContext,
};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::email_inbound::{
    EmailInboundDispatcher, ProductionEmailDispatcher, SingleEmailClientResolver,
};
use ah_rest_server::inbound_email::audit::INBOUND_EMAIL_DISPATCH_EVENT;
use ah_rest_server::inbound_email::nonce::DbInboundNonceStore;
use ah_rest_server::inbound_email::{InboundEmailApi, InboundEmailSettings};
use chrono::Utc;
use inbound_email_support::*;
use reqwest::StatusCode;

const CLAUDE_SENDER: &str = "mail.anthropic.com";
const CLAUDE_LINK: &str = "https://claude.ai/magic-link#0f3a9c2e7b5d41aa";
const ACCOUNT: &str = "claude-alice";
const USER: &str = "alice@example.com";
/// A named-purpose mailbox whose Email Channel agent fails on every message.
const FAILING_RCPT: &str = "alice.reviews@mail.agent-harbor.com";

// ---------------------------------------------------------------------------
// The agent behind the Email Channel (see the module documentation)
// ---------------------------------------------------------------------------

/// What reached the agent: the install's bot address and the subject.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentCall {
    mailbox: String,
    subject: String,
    dkim: DkimResult,
}

#[derive(Default)]
struct RecordingAgent {
    calls: Mutex<Vec<AgentCall>>,
}

impl RecordingAgent {
    fn calls(&self) -> Vec<AgentCall> {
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
        if mailbox == FAILING_RCPT {
            anyhow::bail!("the agent is unavailable");
        }
        self.calls.lock().unwrap().push(AgentCall {
            mailbox,
            subject: event.parsed.subject.clone(),
            dkim: event.dkim,
        });
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Server fixture
// ---------------------------------------------------------------------------

struct DispatchFixture {
    endpoint: Endpoint,
    db: Arc<Database>,
    mailboxes: Arc<LoginMailboxes>,
    agent: Arc<RecordingAgent>,
    template: Option<AddressTemplate>,
    _serve: tokio::task::JoinHandle<()>,
}

impl std::ops::Deref for DispatchFixture {
    type Target = Endpoint;

    fn deref(&self) -> &Endpoint {
        &self.endpoint
    }
}

struct Options {
    queue_capacity: usize,
    /// `None` for a deployment without inbound mailboxes.
    template: Option<AddressTemplate>,
    /// Email Channel installs, by bot address.
    channel_mailboxes: Vec<&'static str>,
    /// Senders bound to a user, whose mail the Email Channel hands its agent.
    bound_senders: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            queue_capacity: 16,
            template: Some(AddressTemplate::for_mail_domain(MAIL_DOMAIN).expect("template")),
            channel_mailboxes: vec![MANAGER_RCPT, FAILING_RCPT],
            bound_senders: vec![USER.to_string()],
        }
    }
}

/// A server with the fixture keyring and DNS, the given queue and address
/// template, Email Channel installs for `channel_mailboxes`, the
/// `bound_senders`, and the production dispatcher it starts on its own.
async fn start(options: Options) -> DispatchFixture {
    let dns = Arc::new(FixtureDns::default());
    dns.publish(
        &format!("{DKIM_SELECTOR}._domainkey.{CLAUDE_SENDER}"),
        &dkim_key_record(),
    );
    dns.publish(
        &format!("{DKIM_SELECTOR}._domainkey.example.com"),
        &dkim_key_record(),
    );

    let config = base_config();
    let mut state = DefaultServerDependencies::new(config.clone())
        .await
        .expect("server dependencies")
        .into_state();
    let settings = InboundEmailSettings {
        address_template: options.template.clone(),
        ..settings(1024 * 1024)
    };
    state.inbound_email = Arc::new(InboundEmailApi::with_queue(
        settings,
        keyring(),
        Arc::new(DbInboundNonceStore::new(Arc::clone(&state.db))),
        InboundMailAuthenticator::new(dns),
        options.queue_capacity,
    ));

    for mailbox in options.channel_mailboxes {
        seed_email_install(&state, mailbox).await;
    }
    for sender in &options.bound_senders {
        state
            .chat_bindings
            .upsert(
                EMAIL_CHANNEL_TYPE,
                sender,
                sender,
                DEFAULT_TENANT_ID,
                "user-alice",
            )
            .await
            .expect("bind the sender");
    }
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
    let mailboxes = Arc::clone(&state.inbound_login_mailboxes);
    let (base, serve) = serve_state(config, state).await;
    DispatchFixture {
        endpoint: Endpoint::new(base),
        db,
        mailboxes,
        agent,
        template: options.template,
        _serve: serve,
    }
}

/// An Email Channel install whose bot mailbox is the agent mailbox `mailbox`.
/// Its transport is the inbound message API, so no IMAP poll loop starts.
async fn seed_email_install(state: &ah_rest_server::state::AppState, mailbox: &str) {
    let channel = state
        .channel_store
        .create(
            &TenantContext::default(),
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
        .expect("create channel");
    state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: EMAIL_CHANNEL_TYPE.to_string(),
            platform_org_id: mailbox.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "bot_email_address": mailbox,
                "transport": "inbound-api",
            })),
            enterprise_id: None,
        })
        .await
        .expect("create email install");
}

impl DispatchFixture {
    /// Mint and register a login address for `account`.
    async fn login_address(&self, account: &str, slug: &str) -> InboundAddress {
        let template = self.template.as_ref().expect("template");
        let address =
            InboundAddress::mint(account, UserSlug::new(slug).ok(), template).expect("mint");
        self.mailboxes.register(&address).await.expect("register");
        address
    }

    /// Open a pending Claude login for `account` (5-minute window).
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

    /// How many login mails are held.
    async fn held(&self) -> u64 {
        self.mailboxes.held_count().await.expect("held count")
    }

    /// Whether a pending login is still open.
    async fn login_open(&self, nonce: uuid::Uuid) -> bool {
        self.mailboxes.is_open(nonce).await.expect("pending login state")
    }

    /// Deliver `body` to `recipients` and wait until every recipient has a
    /// dispatch record; returns the new records.
    async fn deliver(&self, body: &str, recipients: &[&str]) -> Vec<AuditEventRecord> {
        let before = dispatch_records(&self.db).await.len();
        let mut delivery = Delivery::new(body.to_string());
        delivery.envelope_to = recipients.iter().map(|r| r.to_string()).collect();
        let reply = delivery.send(self).await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        assert_eq!(reply.body["status"], "accepted");
        wait_for_records(&self.db, before + recipients.len()).await.split_off(before)
    }
}

/// Every dispatch record in the audit log, oldest first.
async fn dispatch_records(db: &Database) -> Vec<AuditEventRecord> {
    let tenant = TenantContext::default();
    let mut records = AuditEventStore::new(db.pool(), &tenant)
        .list(&AuditEventFilter {
            event_type: Some(AuditEventType::Other(
                INBOUND_EMAIL_DISPATCH_EVENT.to_string(),
            )),
            ..AuditEventFilter::default()
        })
        .await
        .expect("list audit events");
    // Ids grow with insertion; timestamps only have second resolution.
    records.sort_by_key(|r| r.id.0);
    records
}

async fn wait_for_records(db: &Database, count: usize) -> Vec<AuditEventRecord> {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let records = dispatch_records(db).await;
        if records.len() >= count {
            return records;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "expected {count} dispatch records, found {}",
            records.len()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// The outcome code of a record (`delivered`, a drop reason, `handler_failed`).
fn outcome(record: &AuditEventRecord) -> &str {
    record.reason.as_deref().unwrap_or_default()
}

fn details(record: &AuditEventRecord) -> &serde_json::Value {
    record.details.as_ref().expect("details")
}

/// A record carries metadata only: none of `secrets` appears anywhere in it.
fn assert_metadata_only(record: &AuditEventRecord, secrets: &[&str]) {
    let text = format!(
        "{} {} {}",
        record.path,
        record.reason.as_deref().unwrap_or_default(),
        details(record)
    );
    for secret in secrets {
        assert!(
            !text.to_ascii_lowercase().contains(&secret.to_ascii_lowercase()),
            "audit record leaks {secret:?}: {text}"
        );
    }
}

fn claude_login_mail() -> String {
    dkim_signed_message(
        &format!("no-reply@{CLAUDE_SENDER}"),
        CLAUDE_SENDER,
        &format!("Click {CLAUDE_LINK} to sign in to Claude."),
    )
}

/// A mail from the bound user, DKIM-signed by her domain.
fn user_mail(subject: &str, body: &str) -> String {
    dkim_sign(&unsigned_message(USER, subject, body), "example.com")
}

fn authenticator_policy() -> AutonomyPolicy {
    let mut policy = AutonomyPolicy::new(AutonomyLevel::StoredFactors);
    policy.set_account(ACCOUNT, AutonomyLevel::PlusEmail);
    policy
}

// ---------------------------------------------------------------------------
// Verification tests (milestone M3)
// ---------------------------------------------------------------------------

/// A DKIM-valid forwarded Claude login mail to a pending `login-<token>`
/// address is consumed exactly once through `email_link`; a second delivery
/// (before and after consumption) and an unsolicited one are dropped, and no
/// copy of the mail remains.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_login_link_consumed_once() {
    let mut log = TestLog::new("login-link-consumed-once");
    let fx = start(Options::default()).await;
    let address = fx.login_address(ACCOUNT, "alice").await;
    let bob = fx.login_address("claude-bob", "bob").await;
    let nonce = fx.open_login(ACCOUNT).await;
    let mail = claude_login_mail();
    let secrets = [
        address.token().as_str(),
        address.address(),
        CLAUDE_LINK,
        "Sign in to Claude",
    ];

    let records = fx.deliver(&mail, &[address.address()]).await;
    log.record(format!("first: {:?}", details(&records[0])));
    assert_eq!(outcome(&records[0]), "delivered");
    assert!(records[0].allowed);
    assert_eq!(details(&records[0])["purpose"], "login");
    assert_eq!(details(&records[0])["slug"], "alice");
    assert_eq!(details(&records[0])["verdict"], "authenticated");
    assert_metadata_only(&records[0], &secrets);
    assert_eq!(fx.held().await, 1);

    // The forwarder delivers the same mail again before the login driver
    // took it: one message per pending login is held.
    let records = fx.deliver(&mail, &[address.address()]).await;
    assert_eq!(outcome(&records[0]), "duplicate");
    assert!(!records[0].allowed);
    assert_eq!(fx.held().await, 1);

    // The login driver's authenticator consumes it through email_link.
    let policy = authenticator_policy();
    let requests = RecordingLoginRequestSink::new();
    let link_audit = RecordingEmailLinkAudit::new();
    let authenticator = EmailLinkAuthenticator::new(
        ACCOUNT,
        fx.mailboxes.as_ref(),
        &policy,
        &requests,
        &link_audit,
    );
    let resolved = authenticator.resolve(Utc::now()).await.expect("the forwarded link resolves");
    assert_eq!(resolved.url.as_deref(), Some(CLAUDE_LINK));
    assert_eq!(resolved.nonce, nonce);
    assert_eq!(resolved.sender_domain, CLAUDE_SENDER);
    assert_eq!(link_audit.len(), 1);
    assert!(!fx.login_open(nonce).await, "single use");
    assert_eq!(fx.held().await, 0, "nothing of the mail is kept");
    assert!(
        authenticator.resolve(Utc::now()).await.is_err(),
        "nothing left to consume"
    );

    // A later delivery of the same mail no longer correlates.
    let records = fx.deliver(&mail, &[address.address()]).await;
    assert_eq!(outcome(&records[0]), "uncorrelated");
    assert_eq!(fx.held().await, 0);

    // Unsolicited: a registered address with no pending login, and a token
    // nobody registered.
    let unregistered = InboundAddress::mint(
        "nobody",
        UserSlug::new("alice").ok(),
        fx.template.as_ref().expect("template"),
    )
    .expect("mint");
    let records = fx.deliver(&mail, &[bob.address(), unregistered.address()]).await;
    assert_eq!(outcome(&records[0]), "uncorrelated");
    assert_eq!(outcome(&records[1]), "unknown_login_address");
    assert_metadata_only(&records[0], &[bob.token().as_str()]);
    assert_metadata_only(&records[1], &[unregistered.token().as_str()]);
    assert_eq!(fx.held().await, 0);
    assert_eq!(link_audit.len(), 1, "consumed exactly once");
    assert!(fx.agent.calls().is_empty());
}

/// Mail to an unknown purpose or an unknown slug produces an audit record
/// without content and reaches no handler.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_unknown_purpose_dropped_and_audited() {
    let mut log = TestLog::new("unknown-purpose");
    let fx = start(Options::default()).await;
    let unknown_purpose = "alice.billing@mail.agent-harbor.com";
    let unknown_slug = "mallory.manager@mail.agent-harbor.com";
    let mail = user_mail("Quarterly numbers", "Confidential body text 7d1e.");

    let records = fx.deliver(&mail, &[unknown_purpose, unknown_slug]).await;
    for record in &records {
        log.record(format!("{} {:?}", record.path, record.details));
        assert_eq!(outcome(record), "unknown_mailbox");
        assert!(!record.allowed);
        assert_eq!(details(record)["route"], "mailbox");
        assert_eq!(details(record)["verdict"], "authenticated");
        assert_eq!(details(record)["from_domain"], "example.com");
        assert_metadata_only(
            record,
            &[
                "Quarterly numbers",
                "Confidential body text",
                unknown_purpose,
                unknown_slug,
                USER,
            ],
        );
    }
    assert_eq!(details(&records[0])["purpose"], "billing");
    assert_eq!(records[0].path, "inbound-email:billing");
    assert_eq!(details(&records[1])["slug"], "mallory");
    assert_eq!(details(&records[1])["recipient_index"], 2);
    assert!(fx.agent.calls().is_empty(), "no dispatch");
    assert_eq!(fx.held().await, 0);
}

// ---------------------------------------------------------------------------
// Edge tests
// ---------------------------------------------------------------------------

/// Login mail that is not authenticated is never handed to `email_link`:
/// unsigned, tampered after signing, or authenticated for a sender the
/// pending login does not expect.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_login_unauthenticated_not_consumed() {
    let fx = start(Options::default()).await;
    let address = fx.login_address(ACCOUNT, "alice").await;
    let nonce = fx.open_login(ACCOUNT).await;

    let unsigned = unsigned_message(
        &format!("no-reply@{CLAUDE_SENDER}"),
        "Sign in to Claude",
        &format!("Click {CLAUDE_LINK} to sign in."),
    );
    let tampered = claude_login_mail().replace(CLAUDE_LINK, "https://evil.example/steal");
    // Correctly signed, but by a domain the pending login does not allowlist.
    let other_sender = dkim_signed_message(
        "no-reply@example.com",
        "example.com",
        "Click https://evil.example/steal to sign in.",
    );
    let records = fx.deliver(&unsigned, &[address.address()]).await;
    assert_eq!(outcome(&records[0]), "unauthenticated");
    assert_eq!(details(&records[0])["verdict"], "unauthenticated");
    let records = fx.deliver(&tampered, &[address.address()]).await;
    assert_eq!(outcome(&records[0]), "unauthenticated");
    let records = fx.deliver(&other_sender, &[address.address()]).await;
    assert_eq!(outcome(&records[0]), "sender_not_allowed");

    assert!(fx.login_open(nonce).await, "the pending login is untouched");
    assert_eq!(fx.held().await, 0);
}

/// A signature with a body-length tag (`l=`) authenticates only a prefix of
/// the body. Content appended after it — here a second link — must not be
/// trusted, so the message is not handed to any purpose, while a signature
/// over the whole body is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_body_length_tag_not_trusted() {
    let fx = start(Options::default()).await;
    let address = fx.login_address(ACCOUNT, "alice").await;
    let nonce = fx.open_login(ACCOUNT).await;

    let genuine_body = format!("Click {CLAUDE_LINK} to sign in to Claude.\r\n");
    let unsigned = unsigned_message(
        &format!("no-reply@{CLAUDE_SENDER}"),
        "Sign in to Claude",
        genuine_body.trim_end(),
    );
    // Sign the genuine body only, then append a tail as a relaying attacker
    // could: the signature still verifies.
    let signed = dkim_sign_body_prefix(&unsigned, CLAUDE_SENDER, genuine_body.len());
    let extended = format!("{signed}Or use https://evil.example/steal instead.\r\n");

    let records = fx.deliver(&extended, &[address.address(), MANAGER_RCPT]).await;
    for record in &records {
        assert_eq!(outcome(record), "body_length_limited");
        assert_eq!(details(record)["verdict"], "body_length_limited");
    }
    assert!(fx.login_open(nonce).await);
    assert_eq!(fx.held().await, 0);
    assert!(fx.agent.calls().is_empty());

    // The length tag is what decides: the same prefix signature over an
    // unextended message is still a prefix signature.
    let records = fx.deliver(&signed, &[address.address()]).await;
    assert_eq!(outcome(&records[0]), "body_length_limited");
}

/// Named purposes go to the Email Channel install whose bot address is the
/// mailbox; unauthenticated mail to them is dropped; a repeated delivery of
/// one message reaches the agent once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_named_purpose_routed_to_email_channel() {
    let fx = start(Options::default()).await;
    let mail = user_mail("Re: Feedback needed", "Ship it.");

    let records = fx.deliver(&mail, &[MANAGER_RCPT]).await;
    assert_eq!(outcome(&records[0]), "delivered");
    assert_eq!(details(&records[0])["purpose"], "manager");
    assert_eq!(
        fx.agent.calls(),
        vec![AgentCall {
            mailbox: MANAGER_RCPT.to_string(),
            subject: "Re: Feedback needed".to_string(),
            dkim: DkimResult::Pass,
        }]
    );

    // Recipient case does not matter (addresses compare case-insensitively).
    let second = user_mail("Second message", "Thanks.");
    let records = fx.deliver(&second, &[&MANAGER_RCPT.to_ascii_uppercase()]).await;
    assert_eq!(outcome(&records[0]), "delivered");
    assert_eq!(fx.agent.calls().len(), 2);

    // The same message delivered again (another adapter request) is
    // deduplicated by the Email Channel.
    let records = fx.deliver(&second, &[MANAGER_RCPT]).await;
    assert_eq!(outcome(&records[0]), "delivered");
    assert_eq!(fx.agent.calls().len(), 2, "one message, one agent call");

    let unsigned = unsigned_message(USER, "Unsigned", "Please run this.");
    let records = fx.deliver(&unsigned, &[MANAGER_RCPT]).await;
    assert_eq!(outcome(&records[0]), "unauthenticated");
    assert_eq!(fx.agent.calls().len(), 2);
}

/// Recipients outside the mailbox model are dropped and audited without
/// their address: another domain, an invalid local part on the mail domain
/// (`login` without a token), and any recipient of a deployment without
/// inbound mailboxes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_foreign_and_invalid_recipients_dropped() {
    let fx = start(Options::default()).await;
    let foreign = "alice.manager@example.org";
    let invalid = "alice.login@mail.agent-harbor.com";
    let records = fx.deliver(&user_mail("Hello", "Body."), &[foreign, invalid]).await;
    assert_eq!(outcome(&records[0]), "foreign_domain");
    assert_eq!(details(&records[0])["route"], "foreign_domain");
    assert_eq!(outcome(&records[1]), "invalid_address");
    assert_eq!(details(&records[1])["route"], "invalid");
    for record in &records {
        assert_eq!(details(record)["purpose"], serde_json::Value::Null);
        assert_metadata_only(record, &[foreign, invalid, "alice"]);
    }

    let unconfigured = start(Options {
        template: None,
        channel_mailboxes: Vec::new(),
        ..Options::default()
    })
    .await;
    let records = unconfigured.deliver(&user_mail("Hello", "Body."), &[MANAGER_RCPT]).await;
    assert_eq!(outcome(&records[0]), "no_inbound_mailboxes");
    assert_eq!(details(&records[0])["route"], "unconfigured");
    assert!(fx.agent.calls().is_empty());
    assert!(unconfigured.agent.calls().is_empty());
}

/// One message to several recipients is dispatched per recipient,
/// independently: a failing Email Channel handler costs only its own
/// recipient, and the login, manager and unknown recipients after it are
/// still dispatched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_multi_recipient_survives_handler_error() {
    let claude_sender = format!("no-reply@{CLAUDE_SENDER}");
    let fx = start(Options {
        // Bound, so the Email Channel hands Anthropic's mail to its agent too.
        bound_senders: vec![USER.to_string(), claude_sender],
        ..Options::default()
    })
    .await;
    let address = fx.login_address(ACCOUNT, "alice").await;
    let nonce = fx.open_login(ACCOUNT).await;

    let records = fx
        .deliver(
            &claude_login_mail(),
            &[
                FAILING_RCPT,
                address.address(),
                MANAGER_RCPT,
                "alice.unknown@mail.agent-harbor.com",
            ],
        )
        .await;
    assert_eq!(outcome(&records[0]), "handler_failed");
    assert!(!records[0].allowed);
    assert_eq!(details(&records[0])["recipient_index"], 1);
    assert_eq!(outcome(&records[1]), "delivered");
    assert_eq!(outcome(&records[2]), "delivered");
    assert_eq!(outcome(&records[3]), "unknown_mailbox");
    assert!(fx.login_open(nonce).await);
    assert_eq!(fx.held().await, 1, "the login recipient got its mail");
    assert_eq!(
        fx.agent.calls().iter().map(|c| c.mailbox.as_str()).collect::<Vec<_>>(),
        vec![MANAGER_RCPT]
    );

    // The dispatcher keeps running after the failure.
    let records = fx.deliver(&user_mail("Later", "Still there?"), &[MANAGER_RCPT]).await;
    assert_eq!(outcome(&records[0]), "delivered");
    assert_eq!(fx.agent.calls().len(), 2);
}

/// The server consumes the queue: with room for a single message, a run of
/// deliveries is accepted one after another instead of building up to `503`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_queue_consumed_without_backpressure() {
    let fx = start(Options {
        queue_capacity: 1,
        ..Options::default()
    })
    .await;
    for i in 0..6 {
        let records = fx
            .deliver(
                &user_mail(&format!("Message {i}"), "Body."),
                &[MANAGER_RCPT],
            )
            .await;
        assert_eq!(outcome(&records[0]), "delivered");
    }
    assert_eq!(fx.agent.calls().len(), 6);
}

/// Named-purpose mail is routed by the install whose `bot_email_address` is
/// the recipient, whatever its tenant, so a tenant admin must not be able to
/// claim an agent mailbox of the deployment's own mail domain through the
/// IMAP install endpoint: that would hand them another user's agent mail.
/// The refusal comes before any IMAP or SMTP connection is attempted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_inbound_agent_mailbox_not_claimable_by_imap_install() {
    let fx = start(Options {
        channel_mailboxes: Vec::new(),
        ..Options::default()
    })
    .await;
    let url = format!("{}/api/v1/chat/email/install", fx.base);
    let install = |bot: &str| {
        serde_json::json!({
            "org_id": DEFAULT_TENANT_ID,
            "bot_email_address": bot,
            "imap_host": "127.0.0.1",
            "imap_port": 1,
            "imap_username": "u",
            "imap_password": "p",
            "smtp_host": "127.0.0.1",
            "smtp_port": 1,
            "smtp_username": "u",
            "smtp_password": "p",
            "smtp_plaintext": true,
        })
    };
    for bot in [
        MANAGER_RCPT.to_string(),
        format!("  {}  ", MANAGER_RCPT.to_ascii_uppercase()),
        LOGIN_RCPT.to_string(),
    ] {
        let resp = fx.client.post(&url).json(&install(&bot)).send().await.expect("install POST");
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{bot:?}");
        let text = resp.text().await.unwrap_or_default();
        assert!(text.contains("agent mailbox"), "{bot:?}: {text}");
    }
    // An address elsewhere passes this check and fails on the (unreachable)
    // IMAP server instead.
    let resp = fx
        .client
        .post(&url)
        .json(&install("bot@acme.example"))
        .send()
        .await
        .expect("install POST");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(resp.text().await.unwrap_or_default().contains("IMAP"));

    let state_installs = ah_bot_manager::ChatOrgInstallStore::new(Arc::clone(&fx.db))
        .list_active_by_channel_type(EMAIL_CHANNEL_TYPE)
        .await
        .expect("list installs");
    assert!(state_installs.is_empty(), "no install was created");

    // Mail to the mailbox still finds nothing behind it.
    let records = fx.deliver(&user_mail("Hi", "Body."), &[MANAGER_RCPT]).await;
    assert_eq!(outcome(&records[0]), "unknown_mailbox");
    assert!(fx.agent.calls().is_empty());
}
