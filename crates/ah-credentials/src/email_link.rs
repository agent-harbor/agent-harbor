// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scoped email one-time-link forwarding (Credential-Automation **M4**).
//!
//! Several provider logins arrive **by email** (Claude Code's magic-link sign-in,
//! many "verify it's you" challenges). Completing them unattended — without
//! granting AH read access to the user's whole inbox — is the "+Email link" rung
//! of the autonomy dial ([`crate::two_factor::AutonomyLevel::PlusEmail`]). The
//! user forwards **only** the relevant login/verify emails to a secret,
//! per-account AH inbound address; AH sees the one-time link and nothing else.
//! See `specs/Email-Login-Link-Forwarding.md`.
//!
//! The forwarded link is a **bearer credential**, so this module enforces the
//! spec's threat-model controls entirely on the AH side:
//!
//! - **Secret, rotatable inbound address** ([`InboundAddress`]): a
//!   credential-bearing `login-<token>` purpose in the deployment's address model
//!   (`{slug}.login-<token>@{mail-domain}`, see [`crate::inbound_address`]) whose
//!   high-entropy token makes it unguessable; rotatable on demand / suspected
//!   compromise.
//! - **Sender authentication** — only mail whose **DKIM/SPF-verified domain**
//!   (asserted by the Email-Channel inbound surface, [`InboundEmail::authenticated_domain`])
//!   is on the per-account **allowlist** is acted on; everything else is dropped.
//! - **Initiation correlation** — a link is honored **only** when it correlates
//!   to a login AH itself just initiated ([`PendingLinkRequest`]: nonce + expected
//!   sender/subject shape within a short time window). Unsolicited "login links"
//!   — even from a valid domain — are refused.
//! - **Single-use + timing** — each pending request is consumed exactly once;
//!   links past their window, or replays of a consumed request, are refused.
//! - **Isolation** — the inbound reader is a **brokered component**
//!   ([`InboundEmailSource`]) outside the agent's reach; the agent never sees the
//!   mailbox, the address, or the raw link.
//! - **Audit (metadata only)** — every consumed link emits an
//!   [`EmailLinkAuditEvent`] that structurally cannot carry the link/code.

#[cfg(any(test, feature = "test-support"))]
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
#[cfg(any(test, feature = "test-support"))]
use std::sync::PoisonError;

#[cfg(any(test, feature = "test-support"))]
use chrono::Duration;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroize;

use crate::error::{Error, Result};
use crate::inbound_address::{AddressTemplate, InboundAddressError, LoginToken, Purpose, UserSlug};
use crate::login_driver::{CapturedCredential, LoginTransport};
use crate::two_factor::{AutonomyLevel, AutonomyPolicy, LoginRequest, LoginRequestSink};

/// A secret, per-account inbound address the user forwards provider login/verify
/// mail to: the credential-bearing `login-<token>` purpose rendered through the
/// deployment's [`AddressTemplate`] — `{slug}.login-<token>@{mail-domain}` under
/// the default shape (`specs/Communication-Channels.md` §"Inbound email: agent
/// mailboxes"). The token is high-entropy so the address is unguessable; it is
/// rotatable ([`InboundAddress::rotate`]).
///
/// The address is rendered (and its local-part length checked) once, when it is
/// minted, so [`Self::address`] is infallible. `Debug` never prints the token or
/// the address.
#[derive(Clone, PartialEq, Eq)]
pub struct InboundAddress {
    /// The account this address routes mail for.
    account: String,
    /// The user slug embedded in the address, or `None` under a slug-less
    /// template.
    slug: Option<UserSlug>,
    /// The login token.
    token: LoginToken,
    /// The deployment's address template.
    template: AddressTemplate,
    /// The rendered address.
    address: String,
}

impl InboundAddress {
    /// Mint a fresh login address for `account`, owned by the user `slug`, in
    /// the deployment's `template`.
    ///
    /// A slug-less template drops `slug`; a template with a slug slot requires
    /// one ([`InboundAddressError::MissingSlug`]). Fails with
    /// [`InboundAddressError::LocalPartTooLong`] when the slug is too long for
    /// the 64-octet local part.
    pub fn mint(
        account: impl Into<String>,
        slug: Option<UserSlug>,
        template: &AddressTemplate,
    ) -> std::result::Result<Self, InboundAddressError> {
        let slug = if template.has_slug() { slug } else { None };
        Self::with_token(
            account.into(),
            slug,
            template.clone(),
            LoginToken::generate(),
        )
    }

    /// Rotate the address (fresh token, same account/slug/template) — used on
    /// demand or on suspected compromise. The old address stops routing.
    ///
    /// Tokens have a fixed length, so a rotation renders a local part exactly as
    /// long as the one already accepted at mint time; the error path exists only
    /// so no panic is reachable.
    pub fn rotate(&self) -> std::result::Result<Self, InboundAddressError> {
        Self::with_token(
            self.account.clone(),
            self.slug.clone(),
            self.template.clone(),
            LoginToken::generate(),
        )
    }

    fn with_token(
        account: String,
        slug: Option<UserSlug>,
        template: AddressTemplate,
        token: LoginToken,
    ) -> std::result::Result<Self, InboundAddressError> {
        let address = template.render(slug.as_ref(), &Purpose::Login(token.clone()))?;
        Ok(Self {
            account,
            slug,
            token,
            template,
            address,
        })
    }

    /// The account this address routes mail for.
    pub fn account(&self) -> &str {
        &self.account
    }

    /// The user slug embedded in the address (`None` under a slug-less
    /// template).
    pub fn slug(&self) -> Option<&UserSlug> {
        self.slug.as_ref()
    }

    /// The secret login token.
    pub fn token(&self) -> &LoginToken {
        &self.token
    }

    /// The deployment's address template this address was minted in.
    pub fn template(&self) -> &AddressTemplate {
        &self.template
    }

    /// The full inbound address (e.g. `alice.login-<token>@mail.agent-harbor.com`).
    pub fn address(&self) -> &str {
        &self.address
    }

    /// Whether `recipient` (an envelope recipient) is this address. Comparison
    /// is case-insensitive, per the address model; anything that does not parse
    /// under this address's template is not a match.
    pub fn matches(&self, recipient: &str) -> bool {
        self.template.parse(recipient).is_ok_and(|parsed| {
            parsed.slug == self.slug && parsed.purpose.token() == Some(&self.token)
        })
    }
}

impl std::fmt::Debug for InboundAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboundAddress")
            .field("account", &self.account)
            .field("slug", &self.slug)
            .field("token", &self.token)
            .field("template", &self.template.to_string())
            .finish_non_exhaustive()
    }
}

/// A forwarded email as delivered to AH's **Email-Channel inbound** surface.
///
/// The inbound bridge performs DKIM verification and DMARC alignment and sets
/// [`Self::authenticated_domain`] to the cryptographically-authenticated
/// RFC5322.From domain (or `None` when authentication failed or covered only a
/// prefix of the body). This module trusts that field as the
/// sender-authentication signal and layers correlation / single-use / timing on
/// top — it does not re-implement DKIM.
///
/// The body carries a bearer credential, so the text fields are wiped from
/// memory when the value is dropped, and `Debug` prints sizes instead of them.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundEmail {
    /// The DKIM/SPF-authenticated sending domain, or `None` if authentication
    /// failed (an unauthenticated message is never acted on).
    #[serde(default)]
    pub authenticated_domain: Option<String>,
    /// The `From:` header (display form; non-authoritative — the allowlist keys
    /// off [`Self::authenticated_domain`]).
    pub from: String,
    /// The `Subject:` header.
    pub subject: String,
    /// The message body (contains the one-time link / code).
    pub body: String,
    /// When the message was received on the inbound surface.
    pub received_at: DateTime<Utc>,
    /// The lowercase addresses of its `To:` field, **only** when the DKIM
    /// signature that authenticated [`Self::authenticated_domain`] covers
    /// `To:` (its `h=` tag); empty otherwise, so a request scoped to a
    /// recipient ([`PendingLinkRequest::recipient`]) never trusts an
    /// unsigned, forgeable `To:`
    /// ([`crate::email_imap_source::parse_inbound_email`]).
    #[serde(default)]
    pub recipients: Vec<String>,
}

impl Drop for InboundEmail {
    fn drop(&mut self) {
        // Best effort: copies made while parsing the raw message (by the MIME
        // parser) are freed by their owners, not wiped.
        self.body.zeroize();
        self.subject.zeroize();
        self.from.zeroize();
        for recipient in &mut self.recipients {
            recipient.zeroize();
        }
    }
}

impl std::fmt::Debug for InboundEmail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboundEmail")
            .field("authenticated_domain", &self.authenticated_domain)
            .field("subject_len", &self.subject.len())
            .field("body_len", &self.body.len())
            .field("received_at", &self.received_at)
            .finish_non_exhaustive()
    }
}

/// A brokered inbound surface delivering one account's forwarded mail, polled
/// in memory. Test support only (feature `test-support`): wrapped in a
/// [`PolledLinkInbox`] it feeds an [`EmailLinkAuthenticator`] without a
/// database. Production login mail — from the inbound message API, the relay
/// webhooks and the IMAP source alike — reaches the database-backed
/// [`crate::login_mailboxes::LoginMailboxes`] through purpose dispatch.
#[cfg(any(test, feature = "test-support"))]
pub trait InboundEmailSource: Send + Sync {
    /// Take the next delivered inbound message for the bound address, if any.
    fn poll(&self) -> Option<InboundEmail>;
}

/// An in-memory inbound source for tests: forwarded emails are pushed in and
/// drained FIFO.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Default)]
pub struct RecordingInboundSource {
    queue: Mutex<VecDeque<InboundEmail>>,
}

#[cfg(any(test, feature = "test-support"))]
impl RecordingInboundSource {
    /// A fresh empty source.
    pub fn new() -> Self {
        Self::default()
    }

    /// Deliver a forwarded email to the inbound surface.
    pub fn deliver(&self, email: InboundEmail) {
        self.queue.lock().expect("inbound source poisoned").push_back(email);
    }
}

#[cfg(any(test, feature = "test-support"))]
impl InboundEmailSource for RecordingInboundSource {
    fn poll(&self) -> Option<InboundEmail> {
        self.queue.lock().expect("inbound source poisoned").pop_front()
    }
}

/// A pending login-link request: AH recorded that it just initiated a login it
/// expects to trigger an email, so an incoming link can be **correlated** to it.
#[derive(Debug, Clone)]
pub struct PendingLinkRequest {
    /// Correlation nonce.
    pub nonce: Uuid,
    /// The account the login is for.
    pub account: String,
    /// The per-provider DKIM/SPF sender-domain allowlist (lowercased).
    pub allowed_sender_domains: Vec<String>,
    /// A substring the subject must contain (non-secret shape hint), if any.
    pub subject_contains: Option<String>,
    /// The address the login mail must be addressed to (`To:`, covered by
    /// the authenticating DKIM signature), lowercase. A reader of a mailbox
    /// that receives several accounts' mail (the IMAP read, Apple Mail) sets
    /// it to the account's own address, so one account's login never takes
    /// another's mail. `None` where the inbound address already identifies
    /// the account (the login mailboxes).
    pub recipient: Option<String>,
    /// When the request was opened.
    pub issued_at: DateTime<Utc>,
    /// The instant after which the request (and any link for it) is stale.
    pub expires_at: DateTime<Utc>,
}

impl PendingLinkRequest {
    fn domain_allowed(&self, domain: &str) -> bool {
        let d = domain.to_ascii_lowercase();
        self.allowed_sender_domains.iter().any(|a| a.to_ascii_lowercase() == d)
    }

    /// Whether `email` is addressed to this request's recipient (always, when
    /// it names none).
    fn addressed_by(&self, email: &InboundEmail) -> bool {
        self.recipient.as_deref().is_none_or(|recipient| {
            email.recipients.iter().any(|address| address.eq_ignore_ascii_case(recipient))
        })
    }
}

/// Why an inbound link was refused. Refusals are silent to the outside world
/// (the spec drops non-matching mail); the reason is for audit / tests only and
/// never contains the link or code.
#[derive(Debug, Clone, Copy, thiserror::Error, PartialEq, Eq)]
pub enum EmailLinkError {
    /// The message failed DKIM/SPF authentication (no verified domain).
    #[error("inbound message was not DKIM/SPF authenticated")]
    Unauthenticated,
    /// The authenticated domain is not on the account's allowlist.
    #[error("authenticated sender domain is not on the allowlist")]
    SenderNotAllowed,
    /// No open pending request correlates to this message (unsolicited link).
    #[error("no AH-initiated login correlates to this message")]
    Uncorrelated,
    /// A correlating request exists but its time window has elapsed.
    #[error("the correlated login-link request has expired")]
    Expired,
    /// No one-time link/code could be extracted from the message body.
    #[error("no one-time login link or code found in the message")]
    NoLink,
    /// The message is from an allowed sender but not addressed (by a signed
    /// `To:`) to the account the login is for: another account's login mail
    /// in a shared mailbox.
    #[error("the login mail is addressed to another account")]
    WrongRecipient,
}

impl EmailLinkError {
    /// A stable, lowercase identifier for logs and audit records.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unauthenticated => "unauthenticated",
            Self::SenderNotAllowed => "sender_not_allowed",
            Self::Uncorrelated => "uncorrelated",
            Self::Expired => "expired",
            Self::NoLink => "no_link",
            Self::WrongRecipient => "wrong_recipient",
        }
    }
}

/// The extracted one-time material from a correlated, authenticated email.
///
/// The link and the code are bearer credentials: `Debug` prints whether each
/// is present, never its value.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedLink {
    /// The correlation nonce that was consumed.
    pub nonce: Uuid,
    /// The one-time link URL to follow, when the email carried a link.
    pub url: Option<String>,
    /// The one-time code to enter, when the email carried a code (the Anthropic
    /// cross-device shape).
    pub code: Option<String>,
    /// The DKIM/SPF-authenticated sender domain the link came from.
    pub sender_domain: String,
}

impl std::fmt::Debug for ResolvedLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedLink")
            .field("nonce", &self.nonce)
            .field("url", &self.url.as_ref().map(|_| "<redacted>"))
            .field("code", &self.code.as_ref().map(|_| "<redacted>"))
            .field("sender_domain", &self.sender_domain)
            .finish()
    }
}

/// Tracks open pending link requests and enforces single-use / timing /
/// correlation. Consuming a request atomically moves it to the consumed set so a
/// replay is refused.
///
/// The store lives in the memory of one process and is test support only
/// (feature `test-support`). The server keeps its pending logins in its
/// database instead ([`crate::login_mailboxes::LoginMailboxes`]), so every
/// replica sees them, a restart keeps them, and every inbound source (the
/// inbound message API, the relay webhooks, the IMAP source) feeds them.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Default)]
pub struct PendingLinkStore {
    open: Mutex<HashMap<Uuid, PendingLinkRequest>>,
}

#[cfg(any(test, feature = "test-support"))]
impl PendingLinkStore {
    /// A fresh empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Open a pending request for `account` with a per-provider sender allowlist,
    /// an optional subject-shape hint, and a time-to-live window. Returns the
    /// correlation nonce.
    pub fn open(
        &self,
        account: impl Into<String>,
        allowed_sender_domains: Vec<String>,
        subject_contains: Option<String>,
        ttl: Duration,
        now: DateTime<Utc>,
    ) -> Uuid {
        let nonce = Uuid::now_v7();
        self.open.lock().expect("pending store poisoned").insert(
            nonce,
            PendingLinkRequest {
                nonce,
                account: account.into(),
                allowed_sender_domains,
                subject_contains,
                recipient: None,
                issued_at: now,
                expires_at: now + ttl,
            },
        );
        nonce
    }

    /// Whether a nonce is currently open (not yet consumed / expired).
    pub fn is_open(&self, nonce: Uuid) -> bool {
        self.open.lock().expect("pending store poisoned").contains_key(&nonce)
    }

    /// Whether a nonce is open and its window has not elapsed at `now`.
    pub fn is_live(&self, nonce: Uuid, now: DateTime<Utc>) -> bool {
        self.open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&nonce)
            .is_some_and(|req| now <= req.expires_at)
    }

    /// Correlate `email` to an open request of **any** account, enforcing
    /// DKIM/SPF authentication, the sender allowlist, the subject shape, the
    /// time window, and single-use. On success the matching request is
    /// **consumed** (removed from the open set) so a replay is refused, and the
    /// extracted one-time material is returned.
    ///
    /// Prefer [`Self::consume_matching_for_account`] whenever the account the
    /// message is for is known (a store shared by several accounts must not
    /// let one account's mail consume another account's request).
    pub fn consume_matching(
        &self,
        email: &InboundEmail,
        now: DateTime<Utc>,
    ) -> std::result::Result<ResolvedLink, EmailLinkError> {
        self.consume(None, email, now)
    }

    /// [`Self::consume_matching`] restricted to the open requests of
    /// `account` — what [`EmailLinkAuthenticator`] uses, because the inbound
    /// address a message arrived on identifies the account it is for.
    pub fn consume_matching_for_account(
        &self,
        account: &str,
        email: &InboundEmail,
        now: DateTime<Utc>,
    ) -> std::result::Result<ResolvedLink, EmailLinkError> {
        self.consume(Some(account), email, now)
    }

    /// Check, without consuming anything, that `email` would correlate to an
    /// open, unexpired request of `account`, and return that request's nonce.
    ///
    /// The inbound bridge uses this to refuse mail nothing is waiting for at
    /// the door, so credential-bearing mail is never held for a login that was
    /// not initiated. An expired request found this way is removed, exactly as
    /// [`Self::consume_matching`] would.
    pub fn peek_matching(
        &self,
        account: &str,
        email: &InboundEmail,
        now: DateTime<Utc>,
    ) -> std::result::Result<Uuid, EmailLinkError> {
        let domain =
            email.authenticated_domain.as_deref().ok_or(EmailLinkError::Unauthenticated)?;
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let nonce = correlate(open.values(), Some(account), domain, email)?;
        if open.get(&nonce).is_some_and(|req| now > req.expires_at) {
            open.remove(&nonce);
            return Err(EmailLinkError::Expired);
        }
        Ok(nonce)
    }

    fn consume(
        &self,
        account: Option<&str>,
        email: &InboundEmail,
        now: DateTime<Utc>,
    ) -> std::result::Result<ResolvedLink, EmailLinkError> {
        // 1. Sender authentication (DKIM/SPF verified domain present).
        let domain =
            email.authenticated_domain.as_deref().ok_or(EmailLinkError::Unauthenticated)?;

        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);

        // 2. Correlate to an open request (allowlist + subject shape).
        let nonce = correlate(open.values(), account, domain, email)?;

        // 3. Timing window, and 4. single-use: the request leaves the open set
        //    either way, so it can never be correlated again — an expired one
        //    cannot be retried, and a replay of a consumed one is inherently
        //    refused (as `Uncorrelated`).
        let Some(req) = open.remove(&nonce) else {
            return Err(EmailLinkError::Uncorrelated);
        };
        drop(open);
        if now > req.expires_at {
            return Err(EmailLinkError::Expired);
        }

        // 5. Extract the one-time link / code.
        extract_resolved(nonce, domain, email)
    }
}

/// The one-time material of `email`, which consumed the request `nonce` and
/// was authenticated for `domain`, or [`EmailLinkError::NoLink`].
///
/// A sender whose mail shape is known
/// ([`crate::login_sender_profiles::link_shape_for_sender_domain`], keyed by
/// the authenticated domain) yields only its link: exactly one distinct URL
/// with the shape's path, never another URL of the mail and never a code
/// beside it. When such a mail holds no link of the shape, a code is taken
/// from its visible text only. Any other sender's mail yields its first link
/// and the code of its visible text.
pub(crate) fn extract_resolved(
    nonce: Uuid,
    domain: &str,
    email: &InboundEmail,
) -> std::result::Result<ResolvedLink, EmailLinkError> {
    let (url, code) = match crate::login_sender_profiles::link_shape_for_sender_domain(domain) {
        Some(shape) => match extract_shaped_link(&email.body, shape) {
            ShapedLink::One(url) => (Some(url), None),
            // Two different sign-in links: which one this login's is
            // cannot be told, so neither is used.
            ShapedLink::Ambiguous => return Err(EmailLinkError::NoLink),
            ShapedLink::None => (None, extract_code(&email.body)),
        },
        None => (extract_link(&email.body), extract_code(&email.body)),
    };
    if url.is_none() && code.is_none() {
        return Err(EmailLinkError::NoLink);
    }
    Ok(ResolvedLink {
        nonce,
        url,
        code,
        sender_domain: domain.to_string(),
    })
}

/// Find the open request `email` correlates to among `open`: one (of
/// `account`, when given) whose allowlist includes the authenticated `domain`
/// and whose subject shape matches, preferring the most recently issued. The
/// refusal reason is precise but leak-free (audit / tests only). Shared by the
/// in-memory [`PendingLinkStore`] and the database-backed
/// [`crate::login_mailboxes::LoginMailboxes`], so both correlate alike.
pub(crate) fn correlate<'r>(
    open: impl IntoIterator<Item = &'r PendingLinkRequest>,
    account: Option<&str>,
    domain: &str,
    email: &InboundEmail,
) -> std::result::Result<Uuid, EmailLinkError> {
    let mut scoped = open
        .into_iter()
        .filter(|req| account.is_none_or(|a| req.account == a))
        .peekable();
    if scoped.peek().is_none() {
        // Nothing was initiated for this: an unsolicited link.
        return Err(EmailLinkError::Uncorrelated);
    }
    let allowed: Vec<&PendingLinkRequest> =
        scoped.filter(|req| req.domain_allowed(domain)).collect();
    if allowed.is_empty() {
        // Requests are open, but none permits this sender domain.
        return Err(EmailLinkError::SenderNotAllowed);
    }
    let addressed: Vec<&PendingLinkRequest> =
        allowed.into_iter().filter(|req| req.addressed_by(email)).collect();
    if addressed.is_empty() {
        // An allowed sender's login mail, for another account.
        return Err(EmailLinkError::WrongRecipient);
    }
    addressed
        .into_iter()
        .filter(|req| match &req.subject_contains {
            Some(s) => email.subject.contains(s.as_str()),
            None => true,
        })
        .max_by_key(|req| req.issued_at)
        .map(|req| req.nonce)
        // Domain allowed by some open request, but the shape didn't match.
        .ok_or(EmailLinkError::Uncorrelated)
}

/// How much earlier than its pending login was opened a message may have
/// arrived and still be that login's mail ([`accept_for_request`]): the
/// clock skew between Agent Harbor and a mail server's arrival time.
pub const ARRIVAL_CLOCK_SKEW_SECS: i64 = 60;

/// Accept `email` for the one open `request` at `now`, by the same rules the
/// login mailboxes apply at their door (module documentation): an
/// authenticated sender on the request's allowlist, the subject shape, the
/// window, and extractable one-time material. A reader that fetches mail
/// itself rather than receiving it as it arrives (the opt-in IMAP-read
/// fallback, `specs/Email-Login-Link-Forwarding.md` § 6) also needs the
/// message to have **arrived** inside the window: mail that arrived before
/// the login was opened (less [`ARRIVAL_CLOCK_SKEW_SECS`]) is not its mail,
/// so `email.received_at` must be the mail server's arrival time.
///
/// Nothing is consumed here: the caller drops the request on success
/// (single use).
pub fn accept_for_request(
    request: &PendingLinkRequest,
    email: &InboundEmail,
    now: DateTime<Utc>,
) -> std::result::Result<ResolvedLink, EmailLinkError> {
    let domain = email.authenticated_domain.as_deref().ok_or(EmailLinkError::Unauthenticated)?;
    let nonce = correlate(
        std::iter::once(request),
        Some(&request.account),
        domain,
        email,
    )?;
    if now > request.expires_at || email.received_at > request.expires_at {
        return Err(EmailLinkError::Expired);
    }
    if email.received_at < request.issued_at - chrono::Duration::seconds(ARRIVAL_CLOCK_SKEW_SECS) {
        return Err(EmailLinkError::Uncorrelated);
    }
    extract_resolved(nonce, domain, email)
}

/// Why a [`LoginLinkInbox`] produced no link.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InboxError {
    /// No login mail is waiting for the account.
    #[error("no forwarded email available on the inbound surface")]
    Empty,
    /// A login mail was waiting but the correlation engine refused it
    /// (its request was consumed by the attempt where the engine says so).
    #[error("email link refused: {0}")]
    Refused(EmailLinkError),
    /// The inbox's storage failed, or held mail was malformed. The message
    /// never carries mail content.
    #[error("login mailbox unavailable: {0}")]
    Unavailable(String),
    /// Mail is held, but it was sealed under a key this server does not hold
    /// (replicas that disagree on `AH_INBOUND_LOGIN_MAIL_KEY`, or a process
    /// key after a restart). Nothing was consumed: the login is left for a
    /// correctly keyed replica, and otherwise expires with its mail.
    #[error(
        "held login mail does not open with this server's key; the replicas must share \
         AH_INBOUND_LOGIN_MAIL_KEY"
    )]
    KeyMismatch,
}

/// Where an [`EmailLinkAuthenticator`] takes login links from: the next login
/// mail for an account that correlates to one of the account's open pending
/// requests, with that request **consumed** (single use) and the one-time
/// material extracted.
///
/// In production this is [`crate::login_mailboxes::LoginMailboxes`], shared by
/// every server replica through the server database. The test-support
/// `PolledLinkInbox` combines an in-memory `InboundEmailSource` with the
/// in-memory `PendingLinkStore`.
#[async_trait::async_trait]
pub trait LoginLinkInbox: Send + Sync {
    /// Take the next login link of `account` at `now`.
    async fn take_link(
        &self,
        account: &str,
        now: DateTime<Utc>,
    ) -> std::result::Result<ResolvedLink, InboxError>;
}

/// A [`LoginLinkInbox`] over an [`InboundEmailSource`] and an in-memory
/// [`PendingLinkStore`]: polls one message and consumes the account's
/// request it correlates to ([`PendingLinkStore::consume_matching_for_account`]).
/// Test support only (feature `test-support`).
#[cfg(any(test, feature = "test-support"))]
pub struct PolledLinkInbox<'a, S: InboundEmailSource> {
    source: &'a S,
    store: &'a PendingLinkStore,
}

#[cfg(any(test, feature = "test-support"))]
impl<'a, S: InboundEmailSource> PolledLinkInbox<'a, S> {
    /// An inbox polling `source` and correlating against `store`.
    pub fn new(source: &'a S, store: &'a PendingLinkStore) -> Self {
        Self { source, store }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[async_trait::async_trait]
impl<S: InboundEmailSource> LoginLinkInbox for PolledLinkInbox<'_, S> {
    async fn take_link(
        &self,
        account: &str,
        now: DateTime<Utc>,
    ) -> std::result::Result<ResolvedLink, InboxError> {
        let email = self.source.poll().ok_or(InboxError::Empty)?;
        self.store
            .consume_matching_for_account(account, &email, now)
            .map_err(InboxError::Refused)
    }
}

/// Every `http(s)` URL of an email body, in order, with the trailing
/// punctuation of prose and HTML's `&amp;` undone.
fn body_urls(body: &str) -> impl Iterator<Item = String> + '_ {
    static URL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"https?://[^\s\)\]\}<>\x22']+").expect("valid regex")
    });
    URL.find_iter(body).map(|m| {
        m.as_str()
            .trim_end_matches(['.', ','])
            .replace("&amp;", "&")
            .replace("&#38;", "&")
            .replace("&#x26;", "&")
    })
}

/// Extract the first `http(s)` URL from an email body (the one-time login
/// link of a sender whose shape is not known).
fn extract_link(body: &str) -> Option<String> {
    body_urls(body).next()
}

/// What [`extract_shaped_link`] found.
enum ShapedLink {
    One(String),
    Ambiguous,
    None,
}

/// The one distinct URL of `body` whose path is `shape`'s and that carries
/// no userinfo. The others found are wiped.
fn extract_shaped_link(
    body: &str,
    shape: crate::login_sender_profiles::LoginLinkShape,
) -> ShapedLink {
    let mut found: Vec<zeroize::Zeroizing<String>> = Vec::new();
    for candidate in body_urls(body) {
        let candidate = zeroize::Zeroizing::new(candidate);
        let Ok(url) = url::Url::parse(&candidate) else {
            continue;
        };
        let matches = url.path() == shape.path
            && url.username().is_empty()
            && url.password().is_none()
            && url.host().is_some();
        if matches && !found.iter().any(|f| f.as_str() == candidate.as_str()) {
            found.push(candidate);
        }
    }
    match found.len() {
        0 => ShapedLink::None,
        1 => ShapedLink::One(found.pop().map(|f| f.to_string()).unwrap_or_default()),
        _ => ShapedLink::Ambiguous,
    }
}

/// The text a reader sees: an HTML body without its `<style>`, `<script>`
/// and `<head>` content and without tags (attribute values such as colours
/// and sizes are markup, not text); a plain-text body unchanged.
fn visible_text(body: &str) -> std::borrow::Cow<'_, str> {
    static HIDDEN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?is)<(style|script|head)\b.*?</(style|script|head)\s*>")
            .expect("valid regex")
    });
    static TAG: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?s)<[^>]*>").expect("valid regex"));
    if !body.contains('<') {
        return std::borrow::Cow::Borrowed(body);
    }
    let without_hidden = HIDDEN.replace_all(body, " ");
    std::borrow::Cow::Owned(TAG.replace_all(&without_hidden, " ").into_owned())
}

/// Extract a 6-8 digit one-time code from the visible text of a body that
/// carries a code rather than a link. A run of digits inside markup (a CSS
/// colour such as `#141414`, a size) or glued to a `#` is not a code.
fn extract_code(body: &str) -> Option<String> {
    static CODE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(^|[^#\w])(\d{6,8})\b").expect("valid regex")
    });
    let text = visible_text(body);
    CODE.captures(&text).map(|c| c[2].to_string())
}

/// A structurally-secret-free audit row for a consumed login link. There is no
/// field that can carry the link or code — only non-secret metadata — so logging
/// / serializing it can never leak the bearer credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailLinkAuditEvent {
    /// Unique id of this audit row.
    pub id: Uuid,
    /// Always `"email_login_link_consumed"`.
    pub action: String,
    /// The account the link authenticated.
    pub account: String,
    /// The correlation nonce that was consumed.
    pub nonce: Uuid,
    /// The DKIM/SPF-authenticated sender domain (non-secret).
    pub sender_domain: String,
    /// When the link was consumed.
    pub at: DateTime<Utc>,
}

/// Sink email-link audit rows are written to. Tests use
/// [`RecordingEmailLinkAudit`].
pub trait EmailLinkAuditSink: Send + Sync {
    /// Record one consumed-link audit row.
    fn record(&self, event: EmailLinkAuditEvent);
}

/// An in-memory recording audit sink for tests.
#[derive(Debug, Default)]
pub struct RecordingEmailLinkAudit {
    events: Mutex<Vec<EmailLinkAuditEvent>>,
}

impl RecordingEmailLinkAudit {
    /// A fresh empty sink.
    pub fn new() -> Self {
        Self::default()
    }
    /// Snapshot of recorded events.
    pub fn events(&self) -> Vec<EmailLinkAuditEvent> {
        self.events.lock().expect("email audit sink poisoned").clone()
    }
    /// Number of events recorded.
    pub fn len(&self) -> usize {
        self.events.lock().expect("email audit sink poisoned").len()
    }
    /// Whether no events recorded.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl EmailLinkAuditSink for RecordingEmailLinkAudit {
    fn record(&self, event: EmailLinkAuditEvent) {
        self.events.lock().expect("email audit sink poisoned").push(event);
    }
}

/// The Email-OTP / magic-link authenticator: gated by the autonomy dial, it
/// takes a correlated, authenticated, single-use-consumed forwarded link from
/// the brokered [`LoginLinkInbox`], audits (metadata only), and completes the
/// login by following the one-time link in the executor browser transport.
pub struct EmailLinkAuthenticator<'a> {
    account: String,
    inbox: &'a dyn LoginLinkInbox,
    policy: &'a AutonomyPolicy,
    login_requests: &'a dyn LoginRequestSink,
    audit: &'a dyn EmailLinkAuditSink,
}

impl<'a> EmailLinkAuthenticator<'a> {
    /// Build the authenticator for `account`, taking links from `inbox`.
    pub fn new(
        account: impl Into<String>,
        inbox: &'a dyn LoginLinkInbox,
        policy: &'a AutonomyPolicy,
        login_requests: &'a dyn LoginRequestSink,
        audit: &'a dyn EmailLinkAuditSink,
    ) -> Self {
        Self {
            account: account.into(),
            inbox,
            policy,
            login_requests,
            audit,
        }
    }

    /// Whether the account's autonomy level permits AH to consume an email link
    /// unattended (requires at least [`AutonomyLevel::PlusEmail`]).
    pub fn autonomy_permits(&self) -> bool {
        self.policy.level_for(&self.account) >= AutonomyLevel::PlusEmail
    }

    /// Resolve a one-time link/code from the inbound surface: enforce the autonomy
    /// gate, take an authenticated, correlated, single-use-consumed link from
    /// the inbox, and audit. On a policy refusal a durable [`LoginRequest`] is
    /// raised (human fallback).
    pub async fn resolve(&self, now: DateTime<Utc>) -> Result<ResolvedLink> {
        if !self.autonomy_permits() {
            self.login_requests.raise(LoginRequest::new(
                &self.account,
                // No dedicated FactorKind for email; recovery-code is the closest
                // "out-of-band code" kind for the escalation record's shape.
                ah_authenticator::FactorKind::RecoveryCode,
                format!(
                    "email login-link consumption requires autonomy {:?} but account is at {:?}; human login required",
                    AutonomyLevel::PlusEmail,
                    self.policy.level_for(&self.account)
                ),
            ));
            return Err(Error::LoginFlow(format!(
                "email-link login refused by autonomy policy (account at {:?}); raised a durable LoginRequest",
                self.policy.level_for(&self.account)
            )));
        }

        // Kept structured: an empty inbox (poll again), a refusal (the login
        // is gone) and a key mismatch (retry elsewhere) call for different
        // answers.
        let resolved = self.inbox.take_link(&self.account, now).await.map_err(Error::Inbox)?;

        // Mandatory audit on a consumed link — metadata only, never the link/code.
        self.audit.record(EmailLinkAuditEvent {
            id: Uuid::now_v7(),
            action: "email_login_link_consumed".to_string(),
            account: self.account.clone(),
            nonce: resolved.nonce,
            sender_domain: resolved.sender_domain.clone(),
            at: now,
        });

        Ok(resolved)
    }

    /// Complete an email-link login end to end: resolve the one-time link, then
    /// follow it in `transport` and capture the credential the provider mints.
    /// Requires the resolved material to carry a link (the magic-link shape);
    /// the code shape is returned by [`Self::resolve`] for the caller to relay.
    pub async fn complete_login<T: LoginTransport + Sync>(
        &self,
        transport: &T,
        now: DateTime<Utc>,
    ) -> Result<CapturedCredential> {
        let resolved = self.resolve(now).await?;
        let url = resolved.url.as_deref().ok_or_else(|| {
            Error::LoginFlow(
                "email carried a code, not a link; relay the code to the requester".into(),
            )
        })?;
        crate::login_mail_channel::follow_login_link(transport, url).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbound_address_is_high_entropy_and_rotatable() {
        let template = AddressTemplate::for_mail_domain("mail.agent-harbor.test").unwrap();
        let slug = UserSlug::new("alice").unwrap();
        let a = InboundAddress::mint("acct", Some(slug), &template).unwrap();
        let b = a.rotate().unwrap();
        assert_ne!(a.token(), b.token(), "rotation mints a fresh token");
        assert_ne!(a.address(), b.address(), "the old address stops routing");
        assert_eq!(a.account(), b.account());
        assert_eq!(a.slug(), b.slug());
        assert_eq!(a.token().as_str().len(), 26, "128-bit base32hex token");
        assert!(a.address().starts_with("alice.login-"), "{}", a.address());
        assert!(a.address().ends_with("@mail.agent-harbor.test"));
        assert!(
            a.matches(&a.address().to_ascii_uppercase()),
            "case-insensitive"
        );
        assert!(
            !a.matches(b.address()),
            "a rotated address is a different address"
        );
    }

    #[test]
    fn inbound_address_debug_redacts_the_token() {
        let template = AddressTemplate::for_mail_domain("mail.agent-harbor.test").unwrap();
        let a = InboundAddress::mint("acct", UserSlug::new("alice").ok(), &template).unwrap();
        let debug = format!("{a:?}");
        assert!(!debug.contains(a.token().as_str()), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
    }

    /// A store shared by several accounts (the server's login mailboxes share
    /// one) must never let one account's authenticator consume another
    /// account's pending login, even for mail that would otherwise correlate.
    #[tokio::test]
    async fn authenticator_never_consumes_another_accounts_pending_login() {
        let now = Utc::now();
        let store = PendingLinkStore::new();
        let bob_nonce = store.open(
            "bob",
            vec!["mail.anthropic.com".into()],
            Some("Sign in".into()),
            Duration::minutes(5),
            now,
        );
        let mail = || InboundEmail {
            authenticated_domain: Some("mail.anthropic.com".into()),
            from: "no-reply@mail.anthropic.com".into(),
            subject: "Sign in to Claude".into(),
            body: "Open https://claude.ai/magic-link#abc to sign in.".into(),
            received_at: now,
            recipients: Vec::new(),
        };
        assert_eq!(
            store.peek_matching("alice", &mail(), now),
            Err(EmailLinkError::Uncorrelated)
        );
        assert_eq!(
            store.consume_matching_for_account("alice", &mail(), now),
            Err(EmailLinkError::Uncorrelated)
        );

        let mut policy = AutonomyPolicy::new(AutonomyLevel::StoredFactors);
        policy.set_account("alice", AutonomyLevel::PlusEmail);
        let source = RecordingInboundSource::new();
        source.deliver(mail());
        let requests = crate::two_factor::RecordingLoginRequestSink::new();
        let audit = RecordingEmailLinkAudit::new();
        let inbox = PolledLinkInbox::new(&source, &store);
        let alice = EmailLinkAuthenticator::new("alice", &inbox, &policy, &requests, &audit);
        assert!(
            alice.resolve(now).await.is_err(),
            "alice cannot take bob's login"
        );
        assert!(store.is_open(bob_nonce), "bob's pending login is untouched");
        assert_eq!(audit.len(), 0);

        assert_eq!(
            store.consume_matching_for_account("bob", &mail(), now).map(|r| r.nonce),
            Ok(bob_nonce)
        );
    }

    /// `accept_for_request` applies the door's rules and the arrival window:
    /// mail that arrived before the login was opened is not its mail.
    #[test]
    fn accept_for_request_checks_sender_window_and_arrival() {
        let now = Utc::now();
        let request = PendingLinkRequest {
            nonce: Uuid::now_v7(),
            account: "alice".into(),
            allowed_sender_domains: vec!["mail.anthropic.com".into()],
            subject_contains: None,
            recipient: None,
            issued_at: now,
            expires_at: now + Duration::minutes(10),
        };
        let mail = |domain: Option<&str>, received_at| InboundEmail {
            authenticated_domain: domain.map(str::to_string),
            from: "no-reply@mail.anthropic.com".into(),
            subject: "Sign in".into(),
            body: "Open https://claude.example.test/magic-link#x".into(),
            received_at,
            recipients: Vec::new(),
        };
        let accepted = accept_for_request(&request, &mail(Some("mail.anthropic.com"), now), now)
            .expect("accepted");
        assert_eq!(accepted.nonce, request.nonce);
        for (email, at, expected) in [
            (mail(None, now), now, EmailLinkError::Unauthenticated),
            (
                mail(Some("evil.example.test"), now),
                now,
                EmailLinkError::SenderNotAllowed,
            ),
            (
                mail(Some("mail.anthropic.com"), now - Duration::minutes(5)),
                now,
                EmailLinkError::Uncorrelated,
            ),
            (
                mail(Some("mail.anthropic.com"), now),
                now + Duration::minutes(11),
                EmailLinkError::Expired,
            ),
        ] {
            assert_eq!(accept_for_request(&request, &email, at), Err(expected));
        }
        // Within the clock skew is still the login's mail.
        assert!(
            accept_for_request(
                &request,
                &mail(Some("mail.anthropic.com"), now - Duration::seconds(30)),
                now
            )
            .is_ok()
        );
    }

    #[test]
    fn extract_link_and_code() {
        assert_eq!(
            extract_link("Click https://p.example/verify?token=abc to sign in.").as_deref(),
            Some("https://p.example/verify?token=abc")
        );
        assert_eq!(
            extract_code("Your code is 483920.").as_deref(),
            Some("483920")
        );
        assert!(extract_link("no link here").is_none());
    }
}
