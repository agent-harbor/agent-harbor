// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inbound Email M3, production gap (b): the login mailboxes are shared by
//! every server replica and survive a restart
//! (`specs/Communication-Channels.md` §"Inbound email: agent mailboxes",
//! "Shared login state", "Held mail is encrypted", "Retention").
//!
//! Each test runs real servers — `DefaultServerDependencies` and
//! `Server::with_state`, so the login mailboxes are the production wiring over
//! the server's own database and configured login mail key — on a shared
//! SQLite file and on the shared PostgreSQL of
//! `scripts/with-ephemeral-postgres.sh` (`DATABASE_URL`, mandatory: its absence
//! fails the test rather than passing half of it). Mail goes end to end: a
//! signed `POST /api/v1/inbound-email/messages` over loopback HTTP, the real
//! request verification, replay store, DKIM / DMARC verifier, queue and
//! dispatcher. A "replica" is a second server over the same database; a
//! "restart" is a server stopped and a new one started over the same database
//! with the same key — the servers keep no other login state.
//!
//! Tests sharing the PostgreSQL database run concurrently, so every test uses
//! fresh accounts and tokens, finds its dispatch records by the request nonce,
//! and lets time pass only by a short real window, never by moving a clock,
//! so the pruning one test triggers never removes another test's live login.
//!
//! # Fakes
//!
//! * **DNS** (`FixtureDns`, shared through `inbound_email_support`): real DNS
//!   would tie the tests to the network and to third-party zones nobody can
//!   publish test keys in. The DKIM signatures are real.
//!
//! Nothing else is faked; the login driver's part (registering the address,
//! opening the login, consuming through `EmailLinkAuthenticator`) is called
//! directly, as the credential broker will (Credential-Automation M23 CM5).

mod inbound_email_support;

use std::sync::Arc;
use std::time::Duration;

use ah_bot_manager::InboundMailAuthenticator;
use ah_config_types::inbound_email::InboundEmailConfig;
use ah_credentials::email_link::{
    EmailLinkAuthenticator, InboundAddress, InboxError, LoginLinkInbox, RecordingEmailLinkAudit,
};
use ah_credentials::inbound_address::{AddressTemplate, UserSlug};
use ah_credentials::login_mailboxes::LoginMailboxes;
use ah_credentials::two_factor::{AutonomyLevel, AutonomyPolicy, RecordingLoginRequestSink};
use ah_local_db::{
    AuditEventFilter, AuditEventStore, AuditEventType, Database, DatabaseBackend, LoginMailKey,
    TenantContext,
};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::inbound_email::audit::INBOUND_EMAIL_DISPATCH_EVENT;
use ah_rest_server::inbound_email::nonce::DbInboundNonceStore;
use ah_rest_server::inbound_email::{InboundEmailApi, InboundEmailSettings};
use chrono::Utc;
use inbound_email_support::*;
use reqwest::StatusCode;
use sqlx::Row;

const CLAUDE_SENDER: &str = "mail.anthropic.com";
const CLAUDE_LINK: &str = "https://claude.ai/magic-link#5d0c8e1f9a3b47c2";
/// The deployment's login mail key, shared by the replicas.
const LOGIN_MAIL_KEY_HEX: &str = "5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a";

// ---------------------------------------------------------------------------
// Backends and servers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Backend {
    Sqlite,
    Postgres,
}

/// Where the replicas' shared database lives. Keeps the SQLite file's
/// directory alive for the test's duration.
struct SharedDatabase {
    database_path: String,
    _dir: Option<tempfile::TempDir>,
}

impl SharedDatabase {
    fn new(backend: Backend) -> Self {
        match backend {
            Backend::Sqlite => {
                let dir = tempfile::tempdir().expect("tempdir");
                let database_path = dir.path().join("shared.sqlite").display().to_string();
                Self {
                    database_path,
                    _dir: Some(dir),
                }
            }
            Backend::Postgres => {
                let url = std::env::var("DATABASE_URL").expect(
                    "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
                     refusing a vacuous pass",
                );
                assert!(
                    url.starts_with("postgres"),
                    "DATABASE_URL must be PostgreSQL, got {url}"
                );
                Self {
                    database_path: url,
                    _dir: None,
                }
            }
        }
    }

    /// A replica's configuration: the shared database, the hosted mail
    /// domain, and `key` as its `AH_INBOUND_LOGIN_MAIL_KEY`.
    fn config(&self, key: Option<&str>) -> ServerConfig {
        ServerConfig {
            database_path: self.database_path.clone(),
            inbound_email: Box::new(InboundEmailConfig {
                mail_domain: Some(MAIL_DOMAIN.to_string()),
                ..InboundEmailConfig::default()
            }),
            ..base_config()
        }
        .with_inbound_login_mail_key(key)
        .expect("login mail key")
    }
}

/// One running server over the shared database.
struct Replica {
    endpoint: Endpoint,
    db: Arc<Database>,
    mailboxes: Arc<LoginMailboxes>,
    serve: tokio::task::JoinHandle<()>,
}

impl std::ops::Deref for Replica {
    type Target = Endpoint;

    fn deref(&self) -> &Endpoint {
        &self.endpoint
    }
}

impl Replica {
    /// Start a server from `config`. Only the sender verifier's DNS is
    /// replaced (fixture DNS); the login mailboxes are the ones
    /// `DefaultServerDependencies` built from the configuration.
    async fn start(config: ServerConfig) -> Self {
        let dns = Arc::new(FixtureDns::default());
        dns.publish(
            &format!("{DKIM_SELECTOR}._domainkey.{CLAUDE_SENDER}"),
            &dkim_key_record(),
        );
        // The server's futures are large; boxing keeps them off the test
        // thread's stack.
        let mut state = Box::pin(DefaultServerDependencies::new(config.clone()))
            .await
            .expect("server dependencies")
            .into_state();
        let settings = InboundEmailSettings {
            address_template: Some(template()),
            ..settings(1024 * 1024)
        };
        state.inbound_email = Arc::new(InboundEmailApi::with_queue(
            settings,
            keyring(),
            Arc::new(DbInboundNonceStore::new(Arc::clone(&state.db))),
            InboundMailAuthenticator::new(dns),
            16,
        ));
        let db = Arc::clone(&state.db);
        let mailboxes = Arc::clone(&state.inbound_login_mailboxes);
        let (base, serve) = Box::pin(serve_state(config, state)).await;
        Self {
            endpoint: Endpoint::new(base),
            db,
            mailboxes,
            serve,
        }
    }

    /// Stop serving. The replica's state is dropped with it.
    fn stop(self) {
        self.serve.abort();
    }

    /// Post `mail` to `recipient` through this replica and return the outcome
    /// code of its dispatch record.
    async fn deliver(&self, mail: &str, recipient: &str) -> String {
        let mut delivery = Delivery::new(mail.to_string());
        delivery.envelope_to = vec![recipient.to_string()];
        let reply = delivery.send(self).await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        dispatch_outcome(&self.db, &delivery.nonce).await
    }
}

fn template() -> AddressTemplate {
    AddressTemplate::for_mail_domain(MAIL_DOMAIN).expect("template")
}

/// The outcome of the dispatch record of the request with `nonce`, waiting
/// for the dispatcher to write it.
async fn dispatch_outcome(db: &Database, nonce: &str) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let records = AuditEventStore::new(db.pool(), &TenantContext::default())
            .list(&AuditEventFilter {
                event_type: Some(AuditEventType::Other(
                    INBOUND_EMAIL_DISPATCH_EVENT.to_string(),
                )),
                ..AuditEventFilter::default()
            })
            .await
            .expect("list audit events");
        if let Some(record) = records
            .iter()
            .find(|record| record.details.as_ref().is_some_and(|details| details["nonce"] == nonce))
        {
            return record.reason.clone().unwrap_or_default();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no dispatch record for request {nonce}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn claude_login_mail() -> String {
    dkim_signed_message(
        &format!("no-reply@{CLAUDE_SENDER}"),
        CLAUDE_SENDER,
        &format!("Click {CLAUDE_LINK} to sign in to Claude."),
    )
}

fn fresh_account() -> String {
    format!("claude-{}", uuid::Uuid::new_v4().simple())
}

/// Mint and register a login address for `account` through `mailboxes`.
async fn register(mailboxes: &LoginMailboxes, account: &str) -> InboundAddress {
    let address =
        InboundAddress::mint(account, UserSlug::new("alice").ok(), &template()).expect("mint");
    mailboxes.register(&address).await.expect("register");
    address
}

/// Open a pending Claude login for `account` through `mailboxes`.
async fn open_login(
    mailboxes: &LoginMailboxes,
    account: &str,
    ttl: chrono::Duration,
) -> uuid::Uuid {
    mailboxes
        .open(
            account,
            vec![CLAUDE_SENDER.to_string()],
            Some("Sign in".to_string()),
            ttl,
            Utc::now(),
        )
        .await
        .expect("open a pending login")
}

/// The policy of an account whose autonomy allows consuming email links.
fn policy(account: &str) -> AutonomyPolicy {
    let mut policy = AutonomyPolicy::new(AutonomyLevel::StoredFactors);
    policy.set_account(account, AutonomyLevel::PlusEmail);
    policy
}

/// The stored `sealed_mail` of the login `nonce`: `None` when the login row is
/// gone, `Some(None)` while nothing is held.
async fn stored_login(db: &Database, nonce: uuid::Uuid) -> Option<Option<String>> {
    let sql = if db.backend() == DatabaseBackend::Postgres {
        "SELECT sealed_mail FROM inbound_login_requests WHERE nonce = $1"
    } else {
        "SELECT sealed_mail FROM inbound_login_requests WHERE nonce = ?"
    };
    sqlx::query(sql)
        .bind(nonce.to_string())
        .fetch_optional(db.pool())
        .await
        .expect("read the login row")
        .map(|row| row.try_get::<Option<String>, _>("sealed_mail").expect("sealed_mail"))
}

// ---------------------------------------------------------------------------
// Scenarios
// ---------------------------------------------------------------------------

/// A login opened through replica A is fed by mail posted to replica B and
/// consumed exactly once through A's authenticator; a concurrent race of
/// takers on both replicas consumes a held mail exactly once.
async fn shared_across_replicas(log: &mut TestLog, backend: Backend) {
    let shared = SharedDatabase::new(backend);
    let a = Box::pin(Replica::start(shared.config(Some(LOGIN_MAIL_KEY_HEX)))).await;
    let b = Box::pin(Replica::start(shared.config(Some(LOGIN_MAIL_KEY_HEX)))).await;
    let account = fresh_account();
    let address = register(&a.mailboxes, &account).await;
    let nonce = open_login(&a.mailboxes, &account, chrono::Duration::minutes(5)).await;
    let mail = claude_login_mail();

    let outcome = b.deliver(&mail, address.address()).await;
    log.record(format!("{backend:?}: delivered to B: {outcome}"));
    assert_eq!(outcome, "delivered", "B holds mail for A's login");
    assert!(a.mailboxes.held_count().await.unwrap() >= 1);
    assert!(
        matches!(stored_login(&a.db, nonce).await, Some(Some(_))),
        "A sees the mail B holds"
    );
    // The same mail through A: one mail per login, across replicas.
    assert_eq!(a.deliver(&mail, address.address()).await, "duplicate");

    // A's authenticator consumes it (the login driver runs on A).
    let policy = policy(&account);
    let requests = RecordingLoginRequestSink::new();
    let audit = RecordingEmailLinkAudit::new();
    let on_a =
        EmailLinkAuthenticator::new(&account, a.mailboxes.as_ref(), &policy, &requests, &audit);
    let resolved = on_a.resolve(Utc::now()).await.expect("A takes the link B received");
    assert_eq!(resolved.url.as_deref(), Some(CLAUDE_LINK));
    assert_eq!(resolved.nonce, nonce);
    assert_eq!(resolved.sender_domain, CLAUDE_SENDER);
    assert_eq!(audit.len(), 1);
    // Exactly once: neither replica has anything left, and the login is gone.
    let on_b =
        EmailLinkAuthenticator::new(&account, b.mailboxes.as_ref(), &policy, &requests, &audit);
    assert!(on_b.resolve(Utc::now()).await.is_err(), "B finds nothing");
    assert!(
        on_a.resolve(Utc::now()).await.is_err(),
        "A finds nothing more"
    );
    assert_eq!(audit.len(), 1, "consumed exactly once");
    assert!(!b.mailboxes.is_open(nonce).await.unwrap());
    assert_eq!(b.deliver(&mail, address.address()).await, "uncorrelated");

    // Race: a held mail and eight concurrent takers, four on each replica.
    let raced = open_login(&b.mailboxes, &account, chrono::Duration::minutes(5)).await;
    assert_eq!(b.deliver(&mail, address.address()).await, "delivered");
    let mut takers = Vec::new();
    for index in 0..8 {
        let mailboxes = Arc::clone(if index % 2 == 0 {
            &a.mailboxes
        } else {
            &b.mailboxes
        });
        let account = account.clone();
        takers.push(tokio::spawn(async move {
            mailboxes.take_link(&account, Utc::now()).await
        }));
    }
    let mut won = Vec::new();
    for taker in takers {
        match taker.await.expect("join") {
            Ok(resolved) => won.push(resolved.nonce),
            Err(InboxError::Empty) => {}
            Err(other) => panic!("unexpected take failure: {other}"),
        }
    }
    log.record(format!("{backend:?}: race winners: {won:?}"));
    assert_eq!(won, vec![raced], "exactly one concurrent take succeeds");
    assert!(stored_login(&a.db, raced).await.is_none());

    a.stop();
    b.stop();
}

/// Registrations, pending logins and held mail survive a restart: a login
/// registered and opened before one restart is fed after it, and its held
/// mail is consumed after another.
async fn survives_restart(log: &mut TestLog, backend: Backend) {
    let shared = SharedDatabase::new(backend);
    let account = fresh_account();
    let first = Box::pin(Replica::start(shared.config(Some(LOGIN_MAIL_KEY_HEX)))).await;
    let address = register(&first.mailboxes, &account).await;
    let nonce = open_login(&first.mailboxes, &account, chrono::Duration::minutes(5)).await;
    first.stop();

    let second = Box::pin(Replica::start(shared.config(Some(LOGIN_MAIL_KEY_HEX)))).await;
    let outcome = second.deliver(&claude_login_mail(), address.address()).await;
    log.record(format!("{backend:?}: delivered after restart: {outcome}"));
    assert_eq!(
        outcome, "delivered",
        "the registration and the login survived"
    );
    second.stop();

    let third = Box::pin(Replica::start(shared.config(Some(LOGIN_MAIL_KEY_HEX)))).await;
    let resolved = third
        .mailboxes
        .take_link(&account, Utc::now())
        .await
        .expect("the held mail survived the restart");
    assert_eq!(resolved.nonce, nonce);
    assert_eq!(resolved.url.as_deref(), Some(CLAUDE_LINK));

    // Unregistering stops routing for good, across restarts too.
    assert!(third.mailboxes.unregister(&address).await.unwrap());
    third.stop();
    let fourth = Box::pin(Replica::start(shared.config(Some(LOGIN_MAIL_KEY_HEX)))).await;
    open_login(&fourth.mailboxes, &account, chrono::Duration::minutes(5)).await;
    assert_eq!(
        fourth.deliver(&claude_login_mail(), address.address()).await,
        "unknown_login_address"
    );
    fourth.stop();
}

/// Held mail is ciphertext at rest, and its row is deleted when the login is
/// consumed and when the login's window has passed.
async fn held_mail_deleted(log: &mut TestLog, backend: Backend) {
    let shared = SharedDatabase::new(backend);
    let server = Box::pin(Replica::start(shared.config(Some(LOGIN_MAIL_KEY_HEX)))).await;
    let account = fresh_account();
    let address = register(&server.mailboxes, &account).await;

    // Consumed: the row goes in the consuming transaction.
    let consumed = open_login(&server.mailboxes, &account, chrono::Duration::minutes(5)).await;
    assert_eq!(
        server.deliver(&claude_login_mail(), address.address()).await,
        "delivered"
    );
    let sealed = stored_login(&server.db, consumed).await.flatten().expect("the mail is held");
    log.record(format!(
        "{backend:?}: sealed mail is {} characters",
        sealed.len()
    ));
    for plaintext in [
        CLAUDE_LINK,
        "magic-link",
        "Sign in to Claude",
        CLAUDE_SENDER,
    ] {
        assert!(
            !sealed.contains(plaintext),
            "plaintext at rest: {plaintext}"
        );
    }
    server.mailboxes.take_link(&account, Utc::now()).await.expect("consume");
    assert_eq!(
        stored_login(&server.db, consumed).await,
        None,
        "the login and its held mail are deleted when consumed"
    );

    // Expired: a short real window passes, and the next login-mailbox
    // operation deletes the login with its held mail.
    let expiring = open_login(&server.mailboxes, &account, chrono::Duration::seconds(2)).await;
    assert_eq!(
        server.deliver(&claude_login_mail(), address.address()).await,
        "delivered"
    );
    assert!(matches!(
        stored_login(&server.db, expiring).await,
        Some(Some(_))
    ));
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert_eq!(
        server.mailboxes.take_link(&account, Utc::now()).await,
        Err(InboxError::Empty),
        "an expired login's mail is never handed out"
    );
    assert_eq!(
        stored_login(&server.db, expiring).await,
        None,
        "the expired login and its held mail are deleted"
    );
    server.stop();
}

// ---------------------------------------------------------------------------
// Verification tests (milestone M3, gap (b))
// ---------------------------------------------------------------------------

/// Two servers over one database (a shared SQLite file, then PostgreSQL): a
/// login opened through one is fed by mail posted to the other and consumed
/// exactly once, also under a concurrent race of takers on both. A server on
/// PostgreSQL with inbound mailboxes and no login mail key refuses to start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_inbound_login_mailbox_shared_across_replicas() {
    let mut log = TestLog::new("login-mailbox-shared-across-replicas");
    Box::pin(shared_across_replicas(&mut log, Backend::Sqlite)).await;
    Box::pin(shared_across_replicas(&mut log, Backend::Postgres)).await;

    let refused = Box::pin(DefaultServerDependencies::new(
        SharedDatabase::new(Backend::Postgres).config(None),
    ))
    .await
    .err()
    .expect("PostgreSQL with inbound mailboxes and no key is refused");
    let message = format!("{refused:#}");
    log.record(format!("refused: {message}"));
    assert!(message.contains("AH_INBOUND_LOGIN_MAIL_KEY"), "{message}");
    assert!(
        ServerConfig::default().with_inbound_login_mail_key(Some("not-a-key")).is_err(),
        "a malformed key is a startup error"
    );
    assert!(
        LoginMailKey::decode(LOGIN_MAIL_KEY_HEX).is_some(),
        "the fixture key is a valid deployment key"
    );
}

/// Registration, pending logins and held mail survive dropping and
/// recreating the server state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_inbound_login_state_survives_restart() {
    let mut log = TestLog::new("login-state-survives-restart");
    Box::pin(survives_restart(&mut log, Backend::Sqlite)).await;
    Box::pin(survives_restart(&mut log, Backend::Postgres)).await;
}

/// Held mail is encrypted at rest and deleted after consumption and after
/// expiry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_inbound_login_held_mail_deleted_after_consume_and_expiry() {
    let mut log = TestLog::new("login-held-mail-deleted");
    Box::pin(held_mail_deleted(&mut log, Backend::Sqlite)).await;
    Box::pin(held_mail_deleted(&mut log, Backend::Postgres)).await;
}
