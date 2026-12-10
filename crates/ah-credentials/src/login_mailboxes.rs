// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Login mailboxes: the production [`LoginLinkInbox`] behind the
//! credential-bearing `login-<token>` purpose (Credential-Automation **CM4**,
//! `specs/Email-Login-Link-Forwarding.md`; storage and retention in
//! `specs/Communication-Channels.md` §"Inbound email: agent mailboxes").
//!
//! Purpose dispatch of inbound mail hands every message addressed to a
//! `login-<token>` mailbox to [`LoginMailboxes::deliver`]. The registry knows
//! which account each registered [`InboundAddress`] belongs to, so a message
//! reaches only the authenticator of that account
//! ([`crate::email_link::EmailLinkAuthenticator`] over [`LoginMailboxes`]).
//!
//! Mail is checked at the door, before anything is kept:
//!
//! - the recipient must be a registered login address (token **and** slug);
//! - the message must be authenticated and must correlate to an open,
//!   unexpired pending login of that account (sender allowlist, subject
//!   shape, window — the rules of [`crate::email_link`]) — unsolicited mail is
//!   refused, not stored;
//! - at most one message is held per pending login, so a second delivery of
//!   the same login mail is refused while the first waits, and refused as
//!   uncorrelated once the first was consumed (single use).
//!
//! # Shared state
//!
//! Everything lives in the server database
//! ([`ah_local_db::InboundLoginMailboxStore`]), so every replica that shares
//! it sees the same registry, pending logins and held mail: a login opened
//! through one replica is fed by mail any replica receives, consumed exactly
//! once by whichever replica's authenticator takes it, and a restart loses
//! nothing. The registry stores a SHA-256 of each token
//! ([`ah_local_db::login_token_sha256`]), never the token or the address.
//!
//! Held mail is the extracted text only, sealed under the deployment's
//! [`LoginMailKey`] while it waits, and deleted when its login is consumed
//! (in the consuming transaction), closed, or expired (by the next operation
//! that prunes). In memory it is wiped when dropped ([`InboundEmail`]'s
//! `Drop`, and the opened buffer's).

use std::sync::Arc;

use chrono::{DateTime, Duration, TimeZone, Utc};
use uuid::Uuid;
use zeroize::Zeroizing;

use ah_local_db::{
    Database, HoldOutcome, InboundLoginMailboxStore, LoginMailKey, LoginRequestRow,
    NewLoginRequest, TakeOutcome, login_token_sha256,
};

use crate::email_link::{
    EmailLinkError, InboundAddress, InboundEmail, InboxError, LoginLinkInbox, PendingLinkRequest,
    ResolvedLink, correlate, extract_resolved,
};
use crate::inbound_address::ParsedInboundAddress;

/// The registry of login addresses, the pending logins and the mail held for
/// them, over the server database.
///
/// Shared (`Arc`) between purpose dispatch, which delivers into it, and the
/// credential broker, which registers addresses, opens pending logins
/// ([`Self::open`]) and lets its authenticator take links from it (it is a
/// [`LoginLinkInbox`]).
pub struct LoginMailboxes {
    db: Arc<Database>,
    key: LoginMailKey,
}

impl std::fmt::Debug for LoginMailboxes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginMailboxes").finish_non_exhaustive()
    }
}

/// A message accepted for an account's authenticator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldLogin {
    /// The account the login address belongs to.
    pub account: String,
    /// The pending request the message correlates to.
    pub nonce: Uuid,
}

/// Why a message for a login address was refused. The message is dropped in
/// every case; the reason is metadata (never the address, token or content).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoginDeliveryError {
    /// No registered login address matches the recipient (unknown or rotated
    /// token, or a different slug).
    #[error("no login address is registered for this recipient")]
    UnknownAddress,
    /// Mail for the same pending request is already waiting to be consumed.
    #[error("mail for this pending login is already waiting")]
    Duplicate,
    /// The correlation engine refused the message (unauthenticated, sender
    /// not allowed, unsolicited or expired).
    #[error("login mail refused: {0}")]
    Refused(#[from] EmailLinkError),
    /// The shared store failed; the message could not be evaluated.
    #[error(transparent)]
    Store(#[from] LoginMailboxError),
}

impl LoginDeliveryError {
    /// A stable, lowercase identifier for logs and audit records.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UnknownAddress => "unknown_login_address",
            Self::Duplicate => "duplicate",
            Self::Refused(err) => err.as_str(),
            Self::Store(_) => "store_unavailable",
        }
    }
}

/// A failure of the shared login-mailbox store. The message names the
/// operation and the database error, never a token, address or mail content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("login mailbox store: {0}")]
pub struct LoginMailboxError(String);

impl LoginMailboxError {
    fn from_db(operation: &str, error: ah_local_db::Error) -> Self {
        Self(format!("{operation}: {error}"))
    }
}

/// The domain of a `From:` address (lowercase; empty when it has none).
fn from_domain(from: &str) -> String {
    let address = from.rsplit_once('<').map_or(from, |(_, rest)| rest.trim_end_matches('>'));
    address
        .rsplit_once('@')
        .map(|(_, domain)| domain.trim().trim_end_matches('>').to_ascii_lowercase())
        .unwrap_or_default()
}

/// Unix milliseconds of `at`: the time unit of the shared store.
fn millis(at: DateTime<Utc>) -> i64 {
    at.timestamp_millis()
}

fn from_millis(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ms).single().unwrap_or(DateTime::<Utc>::MIN_UTC)
}

/// The correlation engine's view of a stored pending login. A row whose nonce
/// is not a UUID (written by nothing but a corrupted database) is skipped.
fn pending_request(row: &LoginRequestRow) -> Option<PendingLinkRequest> {
    Some(PendingLinkRequest {
        nonce: Uuid::parse_str(&row.nonce).ok()?,
        account: row.account.clone(),
        allowed_sender_domains: row.allowed_sender_domains.clone(),
        subject_contains: row.subject_contains.clone(),
        // The inbound address the mail arrived on already identifies the
        // account.
        recipient: None,
        issued_at: from_millis(row.issued_at),
        expires_at: from_millis(row.expires_at),
    })
}

impl LoginMailboxes {
    /// Mailboxes over `db`, sealing held mail under `key` (the deployment's
    /// `AH_INBOUND_LOGIN_MAIL_KEY`, or a process key on a single-process
    /// server).
    pub fn new(db: Arc<Database>, key: LoginMailKey) -> Self {
        Self { db, key }
    }

    /// Mailboxes over `db` sealing under a key of this process only: for a
    /// single-process server without a configured key, and tests. Held mail
    /// does not open in another process or after a restart.
    pub fn with_process_key(db: Arc<Database>) -> Self {
        Self::new(db, LoginMailKey::generate_for_process())
    }

    fn store(&self) -> InboundLoginMailboxStore<'_> {
        InboundLoginMailboxStore::new(self.db.pool())
    }

    /// Route mail for `address` to its account. Registering an address that
    /// is already registered replaces it.
    pub async fn register(&self, address: &InboundAddress) -> Result<(), LoginMailboxError> {
        self.store()
            .register_address(
                &login_token_sha256(address.token().as_str()),
                address.account(),
                address.slug().map(|slug| slug.as_str()),
                millis(Utc::now()),
            )
            .await
            .map_err(|e| LoginMailboxError::from_db("registering a login address", e))
    }

    /// Stop routing mail for `address` (after a rotation, or when the account
    /// opts out). Returns whether it was registered.
    pub async fn unregister(&self, address: &InboundAddress) -> Result<bool, LoginMailboxError> {
        self.store()
            .unregister_address(&login_token_sha256(address.token().as_str()))
            .await
            .map_err(|e| LoginMailboxError::from_db("unregistering a login address", e))
    }

    /// Open a pending login for `account`: AH is about to trigger a login
    /// email from a sender on `allowed_sender_domains` (lowercased here),
    /// optionally with a subject containing `subject_contains`, within `ttl`
    /// of `now`. Returns the correlation nonce. Logins whose window has passed
    /// are pruned first.
    pub async fn open(
        &self,
        account: &str,
        allowed_sender_domains: Vec<String>,
        subject_contains: Option<String>,
        ttl: Duration,
        now: DateTime<Utc>,
    ) -> Result<Uuid, LoginMailboxError> {
        self.prune(now).await?;
        let nonce = Uuid::now_v7();
        let domains: Vec<String> = allowed_sender_domains
            .iter()
            .map(|domain| domain.to_ascii_lowercase())
            .collect();
        self.store()
            .open_request(&NewLoginRequest {
                nonce: &nonce.to_string(),
                account,
                allowed_sender_domains: &domains,
                subject_contains: subject_contains.as_deref(),
                issued_at: millis(now),
                expires_at: millis(now + ttl),
            })
            .await
            .map_err(|e| LoginMailboxError::from_db("opening a pending login", e))?;
        Ok(nonce)
    }

    /// Close a pending login the driver abandoned, deleting any mail held for
    /// it. Returns whether it was open.
    pub async fn close(&self, nonce: Uuid) -> Result<bool, LoginMailboxError> {
        self.store()
            .close_request(&nonce.to_string())
            .await
            .map_err(|e| LoginMailboxError::from_db("closing a pending login", e))
    }

    /// Whether a pending login is still open (not consumed, closed or pruned;
    /// its window may have passed if nothing pruned it yet).
    pub async fn is_open(&self, nonce: Uuid) -> Result<bool, LoginMailboxError> {
        self.store()
            .request_exists(&nonce.to_string())
            .await
            .map_err(|e| LoginMailboxError::from_db("reading a pending login", e))
    }

    /// How many messages are currently held, across all accounts.
    pub async fn held_count(&self) -> Result<u64, LoginMailboxError> {
        self.store()
            .held_count()
            .await
            .map_err(|e| LoginMailboxError::from_db("counting held login mail", e))
    }

    async fn prune(&self, now: DateTime<Utc>) -> Result<(), LoginMailboxError> {
        self.store()
            .prune_expired(millis(now))
            .await
            .map(|_| ())
            .map_err(|e| LoginMailboxError::from_db("pruning expired logins", e))
    }

    /// Accept `email`, addressed to `recipient`, for its account's
    /// authenticator — or refuse it (module documentation). `now` is the
    /// correlation time.
    pub async fn deliver(
        &self,
        recipient: &ParsedInboundAddress,
        email: InboundEmail,
        now: DateTime<Utc>,
    ) -> Result<HeldLogin, LoginDeliveryError> {
        let account = self
            .registered_account(recipient)
            .await?
            .ok_or(LoginDeliveryError::UnknownAddress)?;
        // The arrival record (Tier 2's gate reads it): every message that
        // reaches a registered mailbox, held or refused, by metadata only.
        let sender_domain =
            email.authenticated_domain.clone().unwrap_or_else(|| from_domain(&email.from));
        let authenticated = email.authenticated_domain.is_some();
        let outcome = self.deliver_to(&account, email, now).await;
        let code = match &outcome {
            Ok(_) => "delivered",
            Err(error) => error.as_str(),
        };
        self.record_arrival(&account, &sender_domain, authenticated, code, now).await;
        outcome
    }

    /// Record an arrival at the login mailbox `account` (its mailbox id),
    /// best effort: a failure is logged, never fatal to the delivery.
    async fn record_arrival(
        &self,
        account: &str,
        sender_domain: &str,
        authenticated: bool,
        outcome: &str,
        now: DateTime<Utc>,
    ) {
        if let Err(error) = self
            .store()
            .record_arrival(account, millis(now), sender_domain, authenticated, outcome)
            .await
        {
            tracing::warn!(%error, "could not record a login mailbox arrival");
        }
    }

    /// Record that a message addressed to `recipient` was dropped before
    /// delivery because it did not authenticate (the dispatcher refuses such
    /// mail before any handler): its `From:` domain, unauthenticated. Tier 2's
    /// positive probe reads it as a forwarder that broke DKIM. Nothing is
    /// recorded for an unregistered address.
    pub async fn record_unauthenticated(
        &self,
        recipient: &ParsedInboundAddress,
        from_domain: &str,
        outcome: &str,
        now: DateTime<Utc>,
    ) -> Result<(), LoginMailboxError> {
        let Some(account) = self.registered_account(recipient).await? else {
            return Ok(());
        };
        self.record_arrival(&account, from_domain, false, outcome, now).await;
        Ok(())
    }

    /// The mailbox id `recipient`'s token and slug are registered for.
    async fn registered_account(
        &self,
        recipient: &ParsedInboundAddress,
    ) -> Result<Option<String>, LoginMailboxError> {
        let Some(token) = recipient.token() else {
            return Ok(None);
        };
        let registered = self
            .store()
            .find_address(&login_token_sha256(token.as_str()))
            .await
            .map_err(|e| LoginMailboxError::from_db("looking up a login address", e))?;
        Ok(registered
            .filter(|address| {
                address.slug.as_deref() == recipient.slug.as_ref().map(|slug| slug.as_str())
            })
            .map(|address| address.account))
    }

    /// Correlate and hold `email` for the mailbox `account`.
    async fn deliver_to(
        &self,
        account: &str,
        email: InboundEmail,
        now: DateTime<Utc>,
    ) -> Result<HeldLogin, LoginDeliveryError> {
        let account = account.to_string();
        let domain =
            email.authenticated_domain.as_deref().ok_or(EmailLinkError::Unauthenticated)?;
        // Correlate against every pending login of the account, expired ones
        // included, so mail for a login whose window has passed is reported
        // as expired rather than unsolicited; then prune.
        let rows = self
            .store()
            .requests_for_account(&account)
            .await
            .map_err(|e| LoginMailboxError::from_db("reading pending logins", e))?;
        let requests: Vec<PendingLinkRequest> = rows.iter().filter_map(pending_request).collect();
        let correlated = correlate(&requests, Some(&account), domain, &email);
        self.prune(now).await?;
        let nonce = correlated?;
        if requests.iter().any(|req| req.nonce == nonce && now > req.expires_at) {
            return Err(EmailLinkError::Expired.into());
        }

        // Only the text fields are kept; the buffer is wiped when dropped.
        let plaintext = Zeroizing::new(
            serde_json::to_vec(&email)
                .map_err(|e| LoginMailboxError(format!("serializing held login mail: {e}")))?,
        );
        let outcome = self
            .store()
            .hold(
                &self.key,
                &nonce.to_string(),
                &account,
                &plaintext,
                millis(now),
            )
            .await
            .map_err(|e| LoginMailboxError::from_db("holding login mail", e))?;
        match outcome {
            HoldOutcome::Held => Ok(HeldLogin { account, nonce }),
            HoldOutcome::AlreadyHeld => Err(LoginDeliveryError::Duplicate),
            HoldOutcome::Expired => Err(EmailLinkError::Expired.into()),
            // Consumed, closed or pruned since it was read.
            HoldOutcome::Gone => Err(EmailLinkError::Uncorrelated.into()),
        }
    }
}

#[async_trait::async_trait]
impl LoginLinkInbox for LoginMailboxes {
    /// Take the oldest mail held for an open, unexpired login of `account`,
    /// consuming that login in the same transaction (single use across every
    /// replica), and extract its one-time material.
    async fn take_link(
        &self,
        account: &str,
        now: DateTime<Utc>,
    ) -> Result<ResolvedLink, InboxError> {
        self.prune(now).await.map_err(|e| InboxError::Unavailable(e.to_string()))?;
        let outcome = self.store().take(&self.key, account, millis(now)).await.map_err(|e| {
            InboxError::Unavailable(
                LoginMailboxError::from_db("taking held login mail", e).to_string(),
            )
        })?;
        let (request, plaintext) = match outcome {
            // Moved, not copied, into a buffer wiped when dropped.
            TakeOutcome::Taken { request, plaintext } => (request, Zeroizing::new(plaintext)),
            TakeOutcome::Empty => return Err(InboxError::Empty),
            TakeOutcome::Unsealable => return Err(InboxError::KeyMismatch),
        };
        let email: InboundEmail = serde_json::from_slice(&plaintext)
            .map_err(|_| InboxError::Unavailable("held login mail is malformed".to_string()))?;
        drop(plaintext);

        // The login is consumed. Check the mail against it once more — the
        // same rules it was held under, which the database row cannot have
        // changed — and extract the link.
        let request = pending_request(&request)
            .ok_or_else(|| InboxError::Unavailable("pending login is malformed".to_string()))?;
        let domain = email
            .authenticated_domain
            .as_deref()
            .ok_or(InboxError::Refused(EmailLinkError::Unauthenticated))?;
        let nonce = correlate(
            std::slice::from_ref(&request),
            Some(account),
            domain,
            &email,
        )
        .map_err(InboxError::Refused)?;
        extract_resolved(nonce, domain, &email).map_err(InboxError::Refused)
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests over a real (in-memory SQLite) database: the store is the
    //! behavior under test, so nothing is faked. The shared-database,
    //! PostgreSQL and multi-replica behavior is tested in
    //! `ah-local-db/tests/inbound_login_mailboxes.rs` and
    //! `ah-rest-server/tests/inbound_login_replicas.rs`.

    use super::*;
    use crate::inbound_address::{AddressTemplate, UserSlug};

    const SENDER: &str = "mail.anthropic.com";

    fn email(domain: Option<&str>) -> InboundEmail {
        InboundEmail {
            authenticated_domain: domain.map(str::to_string),
            from: format!("no-reply@{SENDER}"),
            subject: "Sign in to Claude".to_string(),
            body: "Open https://claude.ai/magic-link#abc to sign in.".to_string(),
            received_at: Utc::now(),
            recipients: Vec::new(),
        }
    }

    async fn setup() -> (Arc<LoginMailboxes>, InboundAddress, ParsedInboundAddress) {
        let template = AddressTemplate::for_mail_domain("mail.agent-harbor.test").unwrap();
        let address = InboundAddress::mint("acct", UserSlug::new("alice").ok(), &template).unwrap();
        let parsed = template.parse(address.address()).unwrap();
        let db = Arc::new(Database::open_in_memory().await.expect("database"));
        let mailboxes = Arc::new(LoginMailboxes::new(
            db,
            LoginMailKey::generate_for_process(),
        ));
        mailboxes.register(&address).await.unwrap();
        (mailboxes, address, parsed)
    }

    async fn open(mailboxes: &LoginMailboxes, account: &str, now: DateTime<Utc>) -> Uuid {
        mailboxes
            .open(
                account,
                vec![SENDER.into()],
                None,
                Duration::minutes(5),
                now,
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn refuses_unregistered_and_wrong_slug_recipients() {
        let (mailboxes, address, parsed) = setup().await;
        let now = Utc::now();
        open(&mailboxes, "acct", now).await;

        let mut other_slug = parsed.clone();
        other_slug.slug = UserSlug::new("bob").ok();
        assert_eq!(
            mailboxes.deliver(&other_slug, email(Some(SENDER)), now).await,
            Err(LoginDeliveryError::UnknownAddress)
        );

        assert!(mailboxes.unregister(&address).await.unwrap());
        assert_eq!(
            mailboxes.deliver(&parsed, email(Some(SENDER)), now).await,
            Err(LoginDeliveryError::UnknownAddress)
        );
        assert_eq!(mailboxes.held_count().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn holds_one_message_per_pending_request_for_its_account_only() {
        let (mailboxes, _address, parsed) = setup().await;
        let now = Utc::now();
        assert_eq!(
            mailboxes.deliver(&parsed, email(Some(SENDER)), now).await,
            Err(LoginDeliveryError::Refused(EmailLinkError::Uncorrelated)),
            "nothing pending: unsolicited mail is not held"
        );
        // Another account's pending request does not make this mail solicited.
        open(&mailboxes, "other", now).await;
        assert_eq!(
            mailboxes.deliver(&parsed, email(Some(SENDER)), now).await,
            Err(LoginDeliveryError::Refused(EmailLinkError::Uncorrelated))
        );

        let nonce = open(&mailboxes, "acct", now).await;
        assert_eq!(
            mailboxes.deliver(&parsed, email(None), now).await,
            Err(LoginDeliveryError::Refused(EmailLinkError::Unauthenticated))
        );
        let held = mailboxes.deliver(&parsed, email(Some(SENDER)), now).await.unwrap();
        assert_eq!(
            held,
            HeldLogin {
                account: "acct".into(),
                nonce
            }
        );
        assert_eq!(
            mailboxes.deliver(&parsed, email(Some(SENDER)), now).await,
            Err(LoginDeliveryError::Duplicate)
        );

        assert_eq!(
            mailboxes.take_link("other", now).await,
            Err(InboxError::Empty),
            "scoped to the account"
        );
        let resolved = mailboxes.take_link("acct", now).await.unwrap();
        assert_eq!(resolved.nonce, nonce);
        assert_eq!(
            resolved.url.as_deref(),
            Some("https://claude.ai/magic-link#abc")
        );
        assert_eq!(
            mailboxes.take_link("acct", now).await,
            Err(InboxError::Empty)
        );
        assert!(!mailboxes.is_open(nonce).await.unwrap(), "single use");
        assert_eq!(mailboxes.held_count().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn held_mail_is_discarded_when_its_request_closes() {
        let (mailboxes, _address, parsed) = setup().await;
        let now = Utc::now();
        let nonce = open(&mailboxes, "acct", now).await;
        mailboxes.deliver(&parsed, email(Some(SENDER)), now).await.unwrap();
        assert_eq!(mailboxes.held_count().await.unwrap(), 1);
        // The driver abandons the login: the held copy is useless and must
        // not linger.
        assert!(mailboxes.close(nonce).await.unwrap());
        assert!(!mailboxes.is_open(nonce).await.unwrap());
        assert_eq!(
            mailboxes.take_link("acct", now).await,
            Err(InboxError::Empty)
        );
        assert_eq!(mailboxes.held_count().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn expired_requests_refuse_and_purge() {
        let (mailboxes, _address, parsed) = setup().await;
        let now = Utc::now();
        open(&mailboxes, "acct", now).await;
        mailboxes.deliver(&parsed, email(Some(SENDER)), now).await.unwrap();
        let later = now + Duration::minutes(6);
        assert_eq!(
            mailboxes.deliver(&parsed, email(Some(SENDER)), later).await,
            Err(LoginDeliveryError::Refused(EmailLinkError::Expired))
        );
        assert_eq!(
            mailboxes.held_count().await.unwrap(),
            0,
            "mail for the expired request was purged"
        );
        assert_eq!(
            mailboxes.take_link("acct", later).await,
            Err(InboxError::Empty)
        );
    }

    #[tokio::test]
    async fn mail_held_under_another_key_is_not_consumed() {
        let (mailboxes, _address, parsed) = setup().await;
        let now = Utc::now();
        let nonce = open(&mailboxes, "acct", now).await;
        mailboxes.deliver(&parsed, email(Some(SENDER)), now).await.unwrap();
        // A replica with a different key (a misconfigured deployment) cannot
        // open the mail, and so must not consume the login.
        let other = LoginMailboxes::new(
            Arc::clone(&mailboxes.db),
            LoginMailKey::generate_for_process(),
        );
        let refused = other.take_link("acct", now).await;
        assert_eq!(refused, Err(InboxError::KeyMismatch));
        assert!(
            refused
                .unwrap_err()
                .to_string()
                .contains(ah_local_db::INBOUND_LOGIN_MAIL_KEY_ENV),
            "the refusal names the key the replicas must share"
        );
        assert!(mailboxes.is_open(nonce).await.unwrap());
        assert_eq!(mailboxes.take_link("acct", now).await.unwrap().nonce, nonce);
    }
}
