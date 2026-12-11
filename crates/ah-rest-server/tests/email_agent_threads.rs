// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Replies to threads an agent started reach the agent (milestone AQ1 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`;
//! `specs/Communication-Channels.md` EML-AREQ1).
//!
//! Verification entries:
//!
//! 1. `email_reply_from_unbound_sender_to_agent_thread_reaches_owner` — an
//!    agent sends to `vendor@example.test`; a DKIM-authenticated reply from
//!    that address, with `In-Reply-To` naming the agent's message, is
//!    dispatched to the owning session exactly once. Negative control: the
//!    same message without `In-Reply-To`/`References` is dropped.
//! 2. `email_reply_from_colleague_address_matched_by_thread` — a reply from
//!    another address of the vendor's domain, carrying only `References`,
//!    reaches the owner: the thread matches, not the address.
//! 3. `email_reply_failing_dmarc_not_dispatched` — a reply to an agent
//!    thread that fails the authentication gate (DKIM failure under a DMARC
//!    `p=reject` policy) is not dispatched.
//! 4. `email_reply_without_dkim_not_dispatched` — a reply to an agent thread
//!    with no DKIM signature is not dispatched either: the thread's headers
//!    are visible to everyone the agent wrote to, so only an authenticated
//!    sender may use them.
//! 5. `email_conversation_dispatch_launches_task_through_admission` — the
//!    production inner dispatcher (not the scripted one) records the reply
//!    as a conversation dispatch and creates its task through admission,
//!    under the launch settings of the mailbox's `channels` row (here the
//!    owning session no longer exists, so the task carries the thread).
//!
//! 6. `email_reply_to_thread_owned_by_live_session_is_delivered_to_that_session`
//!    — a reply to a thread owned by a running session is pushed into that
//!    session (no new task), once even when the message is redelivered.
//! 7. `email_reply_to_thread_owned_by_stopped_session_resumes_it` — the same
//!    reply to a stopped session resumes it and is delivered to it.
//! 8. `email_reply_falls_back_to_task_carrying_thread_when_session_cannot_resume`
//!    — when the owning session is gone, or its resume is refused, the reply
//!    starts a task whose prompt carries the thread so far.
//!
//! `email_unbound_sender_dropped_silently` (the fourth entry of the plan) is
//! the Email-Channel M2 test of that name in `email_m2.rs`, which must keep
//! passing unchanged.
//!
//! Everything runs against a real Mailpit subprocess (SMTP + HTTP API); no
//! mail leaves the machine. Fixtures are synthetic (`example.test`). Every
//! test writes its full trace to a log file of its own and prints it only
//! when it fails.

mod email_fixtures;

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_bot_manager::{
    ChannelStore, ChatOrgInstall, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    DmarcAction, DmarcPolicy, EMAIL_CHANNEL_TYPE, EmailApiClient, MailpitHttpEmailApiClient,
    OutboundEmail, StaticDkimResolver,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{DEFAULT_TENANT_ID, EmailThreadOwner, EmailThreadOwnerKind, TenantContext};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::dependencies::TaskController;
use ah_rest_server::email_agent_threads::{AgentThreads, ConversationEmailDispatcher};
use ah_rest_server::email_inbound::{
    EmailInboundDispatcher, ProductionEmailDispatcher, QuarantineStore, ScriptedEmailDispatcher,
    StaticDmarcResolver, spawn_mailbox_poll_loop,
};
use ah_rest_server::state::AppState;
use cfdkim::DkimPrivateKey;
use email_fixtures::MailpitFixture;
use rsa::pkcs8::DecodePrivateKey;

const BOT_EMAIL: &str = "procurement@acme.test";
const VENDOR_ADDRESS: &str = "vendor@example.test";
const COLLEAGUE_ADDRESS: &str = "sales@example.test";
const VENDOR_DOMAIN: &str = "example.test";
const OWNER_SESSION: &str = "ses_aq1_owner";

// A synthetic RSA key pair generated for tests only; the public half is
// published in the static DNS fixture below.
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

/// Per-test log file: the full trace goes to a file of its own; on failure
/// the path and size are printed so the log can be opened directly.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create test log file");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// What the mailbox's DMARC enforcement is configured with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Authentication {
    /// No DMARC resolver: a DKIM failure drops the message (M2 behavior).
    DkimOnly,
    /// `p=reject` published for the vendor's domain.
    DmarcReject,
}

/// A booted server with one agent mailbox, polled by the production email
/// dispatcher over a scripted inner dispatcher.
struct Harness {
    mailpit: MailpitFixture,
    state: AppState,
    install: ChatOrgInstall,
    client: Arc<dyn EmailApiClient>,
    inner: Arc<ScriptedEmailDispatcher>,
    threads: AgentThreads,
    _serve: tokio::task::JoinHandle<()>,
    _poll: tokio::task::JoinHandle<()>,
}

async fn seed_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    mailpit: &MailpitFixture,
    channel_agent: Option<&str>,
) -> ChatOrgInstall {
    let channel = channel_store
        .create(
            &TenantContext::default(),
            &CreateChannelParams {
                channel_type: EMAIL_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some("placeholder".to_string()),
                agent: channel_agent.map(str::to_string),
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
        .expect("create chat_org_installs row")
}

impl Harness {
    /// Boot the server and start polling. `production_inner` wires the real
    /// conversation inner dispatcher instead of the scripted one.
    async fn start(authentication: Authentication, production_inner: bool) -> Self {
        Self::start_with_controller(authentication, production_inner, None).await
    }

    /// [`Self::start`] with the task controller that reaches sessions.
    async fn start_with_controller(
        authentication: Authentication,
        production_inner: bool,
        controller: Option<Arc<dyn TaskController>>,
    ) -> Self {
        let mailpit = MailpitFixture::start().await;
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: ":memory:".to_string(),
            ..ServerConfig::default()
        };
        let mut state =
            DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
        state.task_controller = controller;
        let install = seed_install(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            &mailpit,
            production_inner.then_some("claude"),
        )
        .await;
        let server = Server::with_state(config, state.clone()).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let serve = tokio::spawn(async move {
            let _ = bound.serve().await;
        });

        let dkim = Arc::new(StaticDkimResolver::new().with_record(
            format!("{TEST_SELECTOR}._domainkey.{VENDOR_DOMAIN}"),
            vec![TEST_DKIM_PUBLIC_TXT_RECORD.to_string()],
        ));
        let client: Arc<dyn EmailApiClient> = Arc::new(MailpitHttpEmailApiClient::new(
            mailpit.http_api.clone(),
            dkim,
        ));
        let threads = AgentThreads::new(state.db.clone());
        let inner = ScriptedEmailDispatcher::new("scripted agent reply");
        let inner_dispatcher: Arc<dyn EmailInboundDispatcher> = if production_inner {
            ConversationEmailDispatcher::new(state.clone(), threads.clone())
        } else {
            inner.clone()
        };
        let production = match authentication {
            Authentication::DkimOnly => ProductionEmailDispatcher::new(
                inner_dispatcher,
                state.start_token_signer.clone(),
                state.start_token_seen.clone(),
                state.chat_bindings.clone(),
                state.chat_project_bindings.clone(),
                state.chat_org_installs.clone(),
            ),
            Authentication::DmarcReject => {
                let dmarc = Arc::new(StaticDmarcResolver::new());
                dmarc.set(VENDOR_DOMAIN, DmarcPolicy::new(DmarcAction::Reject, 100));
                ProductionEmailDispatcher::with_dmarc(
                    inner_dispatcher,
                    state.start_token_signer.clone(),
                    state.start_token_seen.clone(),
                    state.chat_bindings.clone(),
                    state.chat_project_bindings.clone(),
                    state.chat_org_installs.clone(),
                    dmarc,
                    Arc::new(QuarantineStore::new()),
                    Some(state.chat_webhook_deliveries.clone()),
                )
            }
        };
        assert!(
            production.attach_agent_threads(threads.clone()),
            "threads attach once"
        );
        let poll = spawn_mailbox_poll_loop(
            install.clone(),
            client.clone(),
            production as Arc<dyn EmailInboundDispatcher>,
            state.chat_webhook_deliveries.clone(),
            Duration::from_millis(250),
        );
        Self {
            mailpit,
            state,
            install,
            client,
            inner,
            threads,
            _serve: serve,
            _poll: poll,
        }
    }

    /// An agent (the session `OWNER_SESSION`) writes to the vendor from the
    /// mailbox. Returns the `Message-ID` the mail left with.
    async fn agent_writes_to_vendor(&self) -> String {
        self.agent_session_writes_to_vendor(OWNER_SESSION).await
    }

    /// [`Self::agent_writes_to_vendor`] as the session `session_id`.
    async fn agent_session_writes_to_vendor(&self, session_id: &str) -> String {
        let sent = self
            .threads
            .send(
                &self.install,
                &self.client,
                &EmailThreadOwner {
                    kind: EmailThreadOwnerKind::Session,
                    id: session_id.to_string(),
                },
                OutboundEmail {
                    from: BOT_EMAIL.to_string(),
                    to: vec![VENDOR_ADDRESS.to_string()],
                    cc: Vec::new(),
                    subject: "Quote request for a rack of servers".to_string(),
                    text_body: "Could you quote ten units, delivered?".to_string(),
                    html_body: None,
                    in_reply_to: None,
                    references: Vec::new(),
                },
            )
            .await
            .expect("the agent's message is sent and recorded");
        assert!(!sent.message_id.is_empty(), "the send assigns a Message-ID");
        assert_eq!(
            sent.thread_id, sent.message_id,
            "the first message roots its thread"
        );
        sent.message_id
    }

    /// Wait until Mailpit shows the message with `subject` as read: the
    /// dispatcher has consumed it (dispatched or dropped).
    async fn wait_until_consumed(&self, subject: &str) {
        let consumed = wait_until(Duration::from_secs(15), || async {
            self.mailpit
                .list_messages()
                .await
                .map(|messages| messages.iter().any(|m| m.subject == subject && m.read))
                .unwrap_or(false)
        })
        .await;
        assert!(consumed, "the poll loop consumed the message {subject:?}");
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

/// What a reply carries beyond its sender and body.
struct Reply<'a> {
    from: &'a str,
    message_id: &'a str,
    subject: &'a str,
    body: &'a str,
    /// Extra header lines (`In-Reply-To: <…>`, `References: <…>`).
    threading: Vec<String>,
    /// Sign it as the vendor's domain, then alter the body: the signature
    /// no longer verifies.
    tamper: bool,
    /// Carry no DKIM signature at all.
    unsigned: bool,
}

fn build_reply(reply: &Reply<'_>) -> Vec<u8> {
    let mut headers = vec![
        format!("From: Vendor <{}>", reply.from),
        format!("To: Procurement <{BOT_EMAIL}>"),
        format!("Subject: {}", reply.subject),
        format!("Message-ID: <{}>", reply.message_id),
        "Date: Fri, 11 Jul 2003 21:00:37 -0700".to_string(),
        "MIME-Version: 1.0".to_string(),
        "Content-Type: text/plain; charset=utf-8".to_string(),
    ];
    headers.extend(reply.threading.iter().cloned());
    let raw_email = format!("{}\r\n\r\n{}\r\n", headers.join("\r\n"), reply.body);
    if reply.unsigned {
        return raw_email.into_bytes();
    }
    let private_key = DkimPrivateKey::Rsa(
        rsa::RsaPrivateKey::from_pkcs8_pem(TEST_DKIM_PRIVATE_KEY_PEM)
            .expect("parse test PKCS#8 key"),
    );
    let parsed = mailparse::parse_mail(raw_email.as_bytes()).expect("parse pre-sign");
    let logger = slog::Logger::root(slog::Discard, slog::o!());
    let mut signed_headers = vec!["from", "to", "subject", "date", "message-id"];
    if reply.threading.iter().any(|h| h.starts_with("In-Reply-To")) {
        signed_headers.push("in-reply-to");
    }
    if reply.threading.iter().any(|h| h.starts_with("References")) {
        signed_headers.push("references");
    }
    let signature = cfdkim::SignerBuilder::new()
        .with_signed_headers(&signed_headers)
        .expect("set signed headers")
        .with_selector(TEST_SELECTOR)
        .with_signing_domain(VENDOR_DOMAIN)
        .with_private_key(private_key)
        .with_logger(&logger)
        .build()
        .expect("build signer")
        .sign(&parsed)
        .expect("sign");
    let mut out = format!("{signature}\r\n{raw_email}").into_bytes();
    if reply.tamper {
        let text = String::from_utf8(out).expect("utf-8 message");
        out = text.replace(reply.body, "The body the vendor did not sign.").into_bytes();
    }
    out
}

fn in_reply_to(message_id: &str) -> String {
    format!("In-Reply-To: <{message_id}>")
}

fn references(message_id: &str) -> String {
    format!("References: <{message_id}>")
}

/// Wait a quiet period and check nothing more was dispatched: "exactly
/// once" and "dropped" both need the absence of a late second dispatch.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1500)).await;
}

// ---------------------------------------------------------------------------
// 1. email_reply_from_unbound_sender_to_agent_thread_reaches_owner
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn email_reply_from_unbound_sender_to_agent_thread_reaches_owner() {
    let mut log = TestLog::new("email_reply_from_unbound_sender_to_agent_thread_reaches_owner");
    let h = Harness::start(Authentication::DkimOnly, false).await;
    let sent_id = h.agent_writes_to_vendor().await;
    log.record(format!("agent sent {sent_id} to {VENDOR_ADDRESS}"));

    // The sender has no binding: this is not a bound user.
    assert!(
        h.state
            .chat_bindings
            .get_active(EMAIL_CHANNEL_TYPE, VENDOR_ADDRESS)
            .await
            .expect("binding lookup")
            .is_none(),
        "the vendor is an unbound sender"
    );

    let reply_id = "reply-1@example.test";
    h.mailpit
        .inject_raw(
            VENDOR_ADDRESS,
            BOT_EMAIL,
            &build_reply(&Reply {
                from: VENDOR_ADDRESS,
                message_id: reply_id,
                subject: "Re: Quote request for a rack of servers",
                body: "Ten units, delivered, in three weeks.",
                threading: vec![in_reply_to(&sent_id)],
                tamper: false,
                unsigned: false,
            }),
        )
        .await
        .expect("inject the vendor's reply");
    log.record(format!("vendor reply {reply_id} injected"));

    let dispatched = wait_until(Duration::from_secs(15), || async {
        !h.inner.thread_replies().is_empty()
    })
    .await;
    assert!(dispatched, "the reply is dispatched to the thread's owner");
    settle().await;
    let replies = h.inner.thread_replies();
    log.record(format!("dispatched: {replies:?}"));
    assert_eq!(replies.len(), 1, "dispatched exactly once");
    let (dispatched_id, thread) = &replies[0];
    assert_eq!(dispatched_id, reply_id);
    assert_eq!(
        thread.thread_id, sent_id,
        "the reply joined the agent's thread"
    );
    assert_eq!(
        thread.owner,
        EmailThreadOwner {
            kind: EmailThreadOwnerKind::Session,
            id: OWNER_SESSION.to_string(),
        },
        "the reply went to the session that owns the thread"
    );
    assert_eq!(
        h.inner.seen().len(),
        1,
        "the inner dispatcher saw the message once"
    );

    // Negative control: the same sender, the same signed shape, naming no
    // message the mailbox sent, is dropped as unbound mail always was.
    let control_subject = "Unrelated offer from the same sender";
    h.mailpit
        .inject_raw(
            VENDOR_ADDRESS,
            BOT_EMAIL,
            &build_reply(&Reply {
                from: VENDOR_ADDRESS,
                message_id: "control-1@example.test",
                subject: control_subject,
                body: "Ten units, delivered, in three weeks.",
                threading: Vec::new(),
                tamper: false,
                unsigned: false,
            }),
        )
        .await
        .expect("inject the control");
    h.wait_until_consumed(control_subject).await;
    settle().await;
    log.record("control consumed");
    assert_eq!(
        h.inner.thread_replies().len(),
        1,
        "mail naming no agent message is not dispatched as a thread reply"
    );
    assert_eq!(
        h.inner.seen().len(),
        1,
        "and reaches no inner dispatch at all"
    );
}

// ---------------------------------------------------------------------------
// 2. email_reply_from_colleague_address_matched_by_thread
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn email_reply_from_colleague_address_matched_by_thread() {
    let mut log = TestLog::new("email_reply_from_colleague_address_matched_by_thread");
    let h = Harness::start(Authentication::DkimOnly, false).await;
    let sent_id = h.agent_writes_to_vendor().await;
    log.record(format!("agent sent {sent_id} to {VENDOR_ADDRESS}"));

    // Another address of the vendor's domain, a person the agent never wrote
    // to, answering with only the `References` chain.
    assert_ne!(COLLEAGUE_ADDRESS, VENDOR_ADDRESS);
    let reply_id = "colleague-1@example.test";
    h.mailpit
        .inject_raw(
            COLLEAGUE_ADDRESS,
            BOT_EMAIL,
            &build_reply(&Reply {
                from: COLLEAGUE_ADDRESS,
                message_id: reply_id,
                subject: "Re: Quote request for a rack of servers",
                body: "Forwarded to me; we can do twelve units.",
                threading: vec![references(&sent_id)],
                tamper: false,
                unsigned: false,
            }),
        )
        .await
        .expect("inject the colleague's reply");

    let dispatched = wait_until(Duration::from_secs(15), || async {
        !h.inner.thread_replies().is_empty()
    })
    .await;
    assert!(
        dispatched,
        "a reply from a colleague's address reaches the owner"
    );
    settle().await;
    let replies = h.inner.thread_replies();
    log.record(format!("dispatched: {replies:?}"));
    assert_eq!(replies.len(), 1, "dispatched exactly once");
    assert_eq!(replies[0].0, reply_id);
    assert_eq!(replies[0].1.thread_id, sent_id);
    assert_eq!(replies[0].1.owner.id, OWNER_SESSION);
}

// ---------------------------------------------------------------------------
// 3. email_reply_failing_dmarc_not_dispatched
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn email_reply_failing_dmarc_not_dispatched() {
    let mut log = TestLog::new("email_reply_failing_dmarc_not_dispatched");
    let h = Harness::start(Authentication::DmarcReject, false).await;
    let sent_id = h.agent_writes_to_vendor().await;

    let subject = "Re: Quote request for a rack of servers";
    h.mailpit
        .inject_raw(
            VENDOR_ADDRESS,
            BOT_EMAIL,
            &build_reply(&Reply {
                from: VENDOR_ADDRESS,
                message_id: "forged-1@example.test",
                subject,
                body: "Ten units, delivered, in three weeks.",
                threading: vec![in_reply_to(&sent_id)],
                tamper: true,
                unsigned: false,
            }),
        )
        .await
        .expect("inject the failing reply");
    h.wait_until_consumed(subject).await;
    settle().await;
    log.record("failing reply consumed");
    assert!(
        h.inner.thread_replies().is_empty(),
        "a reply failing DKIM under a p=reject policy is not dispatched to the thread's owner"
    );
    assert!(
        h.inner.seen().is_empty(),
        "and reaches no inner dispatch at all"
    );
}

// ---------------------------------------------------------------------------
// 4. email_reply_without_dkim_not_dispatched
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn email_reply_without_dkim_not_dispatched() {
    let mut log = TestLog::new("email_reply_without_dkim_not_dispatched");
    let h = Harness::start(Authentication::DkimOnly, false).await;
    let sent_id = h.agent_writes_to_vendor().await;

    let subject = "Re: Quote request for a rack of servers";
    h.mailpit
        .inject_raw(
            VENDOR_ADDRESS,
            BOT_EMAIL,
            &build_reply(&Reply {
                from: VENDOR_ADDRESS,
                message_id: "unsigned-1@example.test",
                subject,
                body: "Ten units, delivered, in three weeks.",
                threading: vec![in_reply_to(&sent_id)],
                tamper: false,
                unsigned: true,
            }),
        )
        .await
        .expect("inject the unsigned reply");
    h.wait_until_consumed(subject).await;
    settle().await;
    log.record("unsigned reply consumed");
    assert!(
        h.inner.thread_replies().is_empty(),
        "an unauthenticated reply is not matched to an agent thread"
    );
    assert!(h.inner.seen().is_empty());
}

// ---------------------------------------------------------------------------
// 5. email_conversation_dispatch_launches_task_through_admission
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn email_conversation_dispatch_launches_task_through_admission() {
    let mut log = TestLog::new("email_conversation_dispatch_launches_task_through_admission");
    let h = Harness::start(Authentication::DkimOnly, true).await;
    let sent_id = h.agent_writes_to_vendor().await;

    let reply_id = "reply-2@example.test";
    h.mailpit
        .inject_raw(
            VENDOR_ADDRESS,
            BOT_EMAIL,
            &build_reply(&Reply {
                from: VENDOR_ADDRESS,
                message_id: reply_id,
                subject: "Re: Quote request for a rack of servers",
                body: "Ten units, delivered, in three weeks.",
                threading: vec![in_reply_to(&sent_id)],
                tamper: false,
                unsigned: false,
            }),
        )
        .await
        .expect("inject the vendor's reply");

    // The reply becomes exactly one conversation dispatch, in the thread's
    // conversation, keyed by the reply's own Message-ID.
    let org_id = DEFAULT_TENANT_ID.to_string();
    let dispatched = wait_until(Duration::from_secs(20), || async {
        let mut tx = h.state.db.begin_tenant_tx(&org_id).await.expect("tx");
        let found = ah_local_db::ConversationDispatches::by_message(
            tx.as_mut(),
            &org_id,
            &h.install.channel_id,
            &sent_id,
            &format!("msg:{reply_id}"),
        )
        .await
        .expect("dispatch lookup");
        tx.commit().await.expect("commit");
        found.is_some_and(|dispatch| dispatch.state != "launching")
    })
    .await;
    assert!(
        dispatched,
        "the reply is recorded as a conversation dispatch whose launch went through admission"
    );
    settle().await;
    let mut tx = h.state.db.begin_tenant_tx(&org_id).await.expect("tx");
    let dispatch = ah_local_db::ConversationDispatches::by_message(
        tx.as_mut(),
        &org_id,
        &h.install.channel_id,
        &sent_id,
        &format!("msg:{reply_id}"),
    )
    .await
    .expect("dispatch lookup")
    .expect("the dispatch exists");
    tx.commit().await.expect("commit");
    log.record(format!("dispatch: {dispatch:?}"));
    assert_eq!(dispatch.seq, 1, "the first dispatch of its conversation");
    assert_eq!(dispatch.channel_type, EMAIL_CHANNEL_TYPE);
    // The owning session (`OWNER_SESSION`) does not exist, so the reply starts
    // a task, whose prompt carries the thread.
    assert!(dispatch.prompt.contains("Ten units, delivered, in three weeks."));
    assert!(dispatch.prompt.contains("Could you quote ten units, delivered?"));
}

// ---------------------------------------------------------------------------
// 6-8. A reply reaches the session that owns the thread
// ---------------------------------------------------------------------------

/// A controller that reaches sessions and records what it is asked.
#[derive(Default)]
struct RecordingController {
    /// Messages delivered into a session, structured or by terminal.
    delivered: std::sync::Mutex<Vec<(String, String)>>,
    resumed: std::sync::Mutex<Vec<String>>,
    refuse_resume: bool,
}

impl RecordingController {
    fn delivered(&self) -> Vec<(String, String)> {
        self.delivered.lock().expect("delivered records").clone()
    }

    fn resumed(&self) -> Vec<String> {
        self.resumed.lock().expect("resumed records").clone()
    }
}

#[async_trait::async_trait]
impl TaskController for RecordingController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn resume_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.resumed.lock().expect("resumed records").push(session_id.to_string());
        anyhow::ensure!(!self.refuse_resume, "controller refused resume");
        Ok(())
    }

    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        self.delivered
            .lock()
            .expect("delivered records")
            .push((session_id.to_string(), message.to_string()));
        Ok(())
    }

    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.delivered
            .lock()
            .expect("delivered records")
            .push((session_id.to_string(), message.to_string()));
        Ok(())
    }
}

fn session_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "Acquire ten servers for the organization".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// A session in `status` in the harness's store: the agent that owns a
/// thread.
async fn create_owner_session(state: &AppState, status: SessionStatus) -> String {
    let session_id = state
        .session_store
        .create_session(&session_request())
        .await
        .expect("create the owning session")
        .pop()
        .expect("the owning session's id");
    let mut session = state
        .session_store
        .get_session(&session_id)
        .await
        .expect("read the owning session")
        .expect("the owning session exists");
    session.session.status = status;
    state
        .session_store
        .update_session(&session_id, &session)
        .await
        .expect("set the owning session's status");
    session_id
}

async fn dispatch_of(
    h: &Harness,
    thread_id: &str,
    message_id: &str,
) -> Option<ah_local_db::StoredDispatch> {
    let org_id = DEFAULT_TENANT_ID.to_string();
    let mut tx = h.state.db.begin_tenant_tx(&org_id).await.expect("tx");
    let found = ah_local_db::ConversationDispatches::by_message(
        tx.as_mut(),
        &org_id,
        &h.install.channel_id,
        thread_id,
        &format!("msg:{message_id}"),
    )
    .await
    .expect("dispatch lookup");
    tx.commit().await.expect("commit");
    found
}

/// The vendor's signed reply to `sent_id`.
fn vendor_reply(message_id: &str, sent_id: &str) -> Vec<u8> {
    build_reply(&Reply {
        from: VENDOR_ADDRESS,
        message_id,
        subject: "Re: Quote request for a rack of servers",
        body: "Ten units, delivered, in three weeks.",
        threading: vec![in_reply_to(sent_id)],
        tamper: false,
        unsigned: false,
    })
}

/// Deliver the vendor's reply to the dispatcher a second time, as a poll
/// that failed to mark it read would.
async fn redeliver(h: &Harness, message_id: &str, sent_id: &str) {
    let event = ah_bot_manager::adapters::email::events::parse_email_event(
        99,
        &vendor_reply(message_id, sent_id),
        ah_bot_manager::adapters::email::client::DkimResult::Pass,
    )
    .expect("parse the reply");
    let dispatcher = ConversationEmailDispatcher::new(h.state.clone(), h.threads.clone());
    let thread = h
        .threads
        .thread(&h.install, sent_id)
        .await
        .expect("thread lookup")
        .expect("the thread is recorded");
    dispatcher
        .dispatch_thread_reply(h.install.clone(), event, h.client.clone(), thread)
        .await
        .expect("redelivered dispatch");
}

#[tokio::test(flavor = "multi_thread")]
async fn email_reply_to_thread_owned_by_live_session_is_delivered_to_that_session() {
    let mut log =
        TestLog::new("email_reply_to_thread_owned_by_live_session_is_delivered_to_that_session");
    let controller = Arc::new(RecordingController::default());
    let controller_dyn: Arc<dyn TaskController> = controller.clone();
    let h =
        Harness::start_with_controller(Authentication::DkimOnly, true, Some(controller_dyn)).await;
    let session_id = create_owner_session(&h.state, SessionStatus::Running).await;
    let sent_id = h.agent_session_writes_to_vendor(&session_id).await;

    let reply_id = "reply-live-1@example.test";
    h.mailpit
        .inject_raw(VENDOR_ADDRESS, BOT_EMAIL, &vendor_reply(reply_id, &sent_id))
        .await
        .expect("inject the vendor's reply");
    let delivered = wait_until(Duration::from_secs(20), || async {
        !controller.delivered().is_empty()
    })
    .await;
    assert!(delivered, "the reply is delivered into the owning session");
    settle().await;
    let delivered = controller.delivered();
    log.record(format!("delivered: {delivered:?}"));
    assert_eq!(delivered.len(), 1, "delivered to the session exactly once");
    assert_eq!(delivered[0].0, session_id);
    assert!(delivered[0].1.contains("Ten units, delivered, in three weeks."));
    assert!(
        delivered[0].1.contains(VENDOR_ADDRESS),
        "the session sees who answered"
    );
    assert!(
        controller.resumed().is_empty(),
        "a running session is not resumed"
    );
    assert!(
        dispatch_of(&h, &sent_id, reply_id).await.is_none(),
        "no new task is started for a reply the session received"
    );

    // The same message delivered again (the poll did not mark it read)
    // reaches the session once more only if it is not recognised.
    redeliver(&h, reply_id, &sent_id).await;
    settle().await;
    assert_eq!(
        controller.delivered().len(),
        1,
        "a redelivered message reaches the session once"
    );
    assert!(dispatch_of(&h, &sent_id, reply_id).await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn email_reply_to_thread_owned_by_stopped_session_resumes_it() {
    let mut log = TestLog::new("email_reply_to_thread_owned_by_stopped_session_resumes_it");
    let controller = Arc::new(RecordingController::default());
    let controller_dyn: Arc<dyn TaskController> = controller.clone();
    let h =
        Harness::start_with_controller(Authentication::DkimOnly, true, Some(controller_dyn)).await;
    let session_id = create_owner_session(&h.state, SessionStatus::Stopped).await;
    let sent_id = h.agent_session_writes_to_vendor(&session_id).await;

    let reply_id = "reply-stopped-1@example.test";
    h.mailpit
        .inject_raw(VENDOR_ADDRESS, BOT_EMAIL, &vendor_reply(reply_id, &sent_id))
        .await
        .expect("inject the vendor's reply");
    let delivered = wait_until(Duration::from_secs(20), || async {
        !controller.delivered().is_empty()
    })
    .await;
    assert!(delivered, "the reply is delivered into the resumed session");
    settle().await;
    log.record(format!(
        "resumed: {:?} delivered: {:?}",
        controller.resumed(),
        controller.delivered()
    ));
    assert_eq!(
        controller.resumed(),
        vec![session_id.clone()],
        "the stopped session is resumed once"
    );
    let delivered = controller.delivered();
    assert_eq!(delivered.len(), 1, "delivered exactly once");
    assert_eq!(delivered[0].0, session_id);
    assert!(delivered[0].1.contains("Ten units, delivered, in three weeks."));
    assert!(
        dispatch_of(&h, &sent_id, reply_id).await.is_none(),
        "no new task is started"
    );

    redeliver(&h, reply_id, &sent_id).await;
    settle().await;
    assert_eq!(
        controller.delivered().len(),
        1,
        "a redelivered message reaches the session once"
    );
    assert_eq!(
        controller.resumed().len(),
        1,
        "and does not resume it again"
    );
}

/// The prompt of the task a reply started, once its dispatch has launched.
async fn fallback_prompt(h: &Harness, sent_id: &str, reply_id: &str) -> String {
    let launched = wait_until(Duration::from_secs(20), || async {
        dispatch_of(h, sent_id, reply_id).await.is_some_and(|d| d.state != "launching")
    })
    .await;
    assert!(
        launched,
        "the reply started a task through the conversation path"
    );
    settle().await;
    dispatch_of(h, sent_id, reply_id).await.expect("the dispatch exists").prompt
}

fn assert_prompt_carries_thread(prompt: &str) {
    assert!(
        prompt.contains("Could you quote ten units, delivered?"),
        "the agent's message: {prompt}"
    );
    assert!(
        prompt.contains("Ten units, delivered, in three weeks."),
        "the reply: {prompt}"
    );
    assert!(
        prompt.contains("Quote request for a rack of servers"),
        "the subject: {prompt}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn email_reply_falls_back_to_task_carrying_thread_when_session_cannot_resume() {
    let mut log =
        TestLog::new("email_reply_falls_back_to_task_carrying_thread_when_session_cannot_resume");

    // The owning session no longer exists.
    let controller = Arc::new(RecordingController::default());
    let controller_dyn: Arc<dyn TaskController> = controller.clone();
    let h =
        Harness::start_with_controller(Authentication::DkimOnly, true, Some(controller_dyn)).await;
    let sent_id = h.agent_writes_to_vendor().await;
    let reply_id = "reply-gone-1@example.test";
    h.mailpit
        .inject_raw(VENDOR_ADDRESS, BOT_EMAIL, &vendor_reply(reply_id, &sent_id))
        .await
        .expect("inject the vendor's reply");
    let prompt = fallback_prompt(&h, &sent_id, reply_id).await;
    log.record(format!("gone session prompt: {prompt}"));
    assert_prompt_carries_thread(&prompt);
    assert!(controller.delivered().is_empty());
    drop(h);

    // The owning session is stopped and its resume is refused.
    let controller = Arc::new(RecordingController {
        refuse_resume: true,
        ..Default::default()
    });
    let controller_dyn: Arc<dyn TaskController> = controller.clone();
    let h =
        Harness::start_with_controller(Authentication::DkimOnly, true, Some(controller_dyn)).await;
    let session_id = create_owner_session(&h.state, SessionStatus::Stopped).await;
    let sent_id = h.agent_session_writes_to_vendor(&session_id).await;
    let reply_id = "reply-refused-1@example.test";
    h.mailpit
        .inject_raw(VENDOR_ADDRESS, BOT_EMAIL, &vendor_reply(reply_id, &sent_id))
        .await
        .expect("inject the vendor's reply");
    let prompt = fallback_prompt(&h, &sent_id, reply_id).await;
    log.record(format!("refused resume prompt: {prompt}"));
    assert_eq!(
        controller.resumed(),
        vec![session_id],
        "the resume was tried"
    );
    assert!(
        controller.delivered().is_empty(),
        "nothing reached the session"
    );
    assert_prompt_carries_thread(&prompt);
}
