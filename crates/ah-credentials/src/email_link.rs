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
//! - **Secret, rotatable inbound address** ([`InboundAddress`]): a high-entropy
//!   per-account token (`login+<token>@in.agent-harbor.<domain>`), rotatable on
//!   demand / suspected compromise.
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

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::login_driver::{CapturedCredential, LoginTransport};
use crate::two_factor::{AutonomyLevel, AutonomyPolicy, LoginRequest, LoginRequestSink};

/// A secret, per-account inbound address the user forwards provider login/verify
/// mail to. The token is high-entropy so the address is unguessable; it is
/// rotatable ([`InboundAddress::rotate`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundAddress {
    /// The account this address routes mail for.
    pub account: String,
    /// The high-entropy opaque local-part token (never a guessable value).
    pub token: String,
    /// The inbound domain (`in.agent-harbor.<domain>`).
    pub domain: String,
}

impl InboundAddress {
    /// Mint a fresh high-entropy inbound address for `account` under `domain`.
    pub fn mint(account: impl Into<String>, domain: impl Into<String>) -> Self {
        Self {
            account: account.into(),
            token: high_entropy_token(),
            domain: domain.into(),
        }
    }

    /// Rotate the address (fresh token, same account/domain) — used on demand or
    /// on suspected compromise. The old address stops routing.
    pub fn rotate(&self) -> Self {
        Self {
            account: self.account.clone(),
            token: high_entropy_token(),
            domain: self.domain.clone(),
        }
    }

    /// The full RFC 5233 sub-addressed inbound address
    /// (`login+<token>@in.agent-harbor.<domain>`).
    pub fn address(&self) -> String {
        format!("login+{}@{}", self.token, self.domain)
    }
}

/// A 256-bit URL-safe token, hex-encoded (unguessable inbound-address local part
/// / correlation entropy).
fn high_entropy_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    data_encoding::HEXLOWER.encode(&bytes)
}

/// A forwarded email as delivered to AH's **Email-Channel inbound** surface.
///
/// The real Email Channel performs DKIM/SPF verification and sets
/// [`Self::authenticated_domain`] to the cryptographically-authenticated sending
/// domain (or `None` when authentication failed). This module trusts that field
/// as the sender-authentication signal and layers correlation / single-use /
/// timing on top — it does not re-implement DKIM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
}

/// The brokered Email-Channel inbound surface. In production this is the Email
/// Channel's DKIM/SPF-verified inbound bridge scoped to an [`InboundAddress`];
/// it runs outside the LLM agent's reach. Tests use [`RecordingInboundSource`].
pub trait InboundEmailSource: Send + Sync {
    /// Take the next delivered inbound message for the bound address, if any.
    fn poll(&self) -> Option<InboundEmail>;
}

/// An in-memory inbound source for tests (and a local broker): forwarded emails
/// are pushed in and drained FIFO.
#[derive(Debug, Default)]
pub struct RecordingInboundSource {
    queue: Mutex<VecDeque<InboundEmail>>,
}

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
}

/// Why an inbound link was refused. Refusals are silent to the outside world
/// (the spec drops non-matching mail); the reason is for audit / tests only and
/// never contains the link or code.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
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
}

/// The extracted one-time material from a correlated, authenticated email.
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// Tracks open pending link requests and enforces single-use / timing /
/// correlation. Consuming a request atomically moves it to the consumed set so a
/// replay is refused.
#[derive(Debug, Default)]
pub struct PendingLinkStore {
    open: Mutex<HashMap<Uuid, PendingLinkRequest>>,
}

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

    /// Correlate `email` to an open request, enforcing DKIM/SPF authentication,
    /// the sender allowlist, the subject shape, the time window, and single-use.
    /// On success the matching request is **consumed** (removed from open, added
    /// to consumed) so a replay is refused, and the extracted one-time material
    /// is returned.
    pub fn consume_matching(
        &self,
        email: &InboundEmail,
        now: DateTime<Utc>,
    ) -> std::result::Result<ResolvedLink, EmailLinkError> {
        // 1. Sender authentication (DKIM/SPF verified domain present).
        let domain =
            email.authenticated_domain.as_deref().ok_or(EmailLinkError::Unauthenticated)?;

        let mut open = self.open.lock().expect("pending store poisoned");

        // 2. Correlate: an open request whose allowlist includes this
        //    authenticated domain AND whose subject shape matches. Prefer the
        //    most recently issued such request.
        let candidate = open
            .values()
            .filter(|req| req.domain_allowed(domain))
            .filter(|req| match &req.subject_contains {
                Some(s) => email.subject.contains(s.as_str()),
                None => true,
            })
            .max_by_key(|req| req.issued_at)
            .map(|req| req.nonce);

        let Some(nonce) = candidate else {
            // Compute a precise (audit-only, leak-free) refusal reason from the
            // current open set while still holding the lock.
            let no_open = open.is_empty();
            let domain_on_allowlist = open.values().any(|req| req.domain_allowed(domain));
            return Err(if no_open {
                // Nothing was ever initiated for this: an unsolicited link.
                EmailLinkError::Uncorrelated
            } else if !domain_on_allowlist {
                // Requests are open, but none permits this sender domain.
                EmailLinkError::SenderNotAllowed
            } else {
                // Domain allowed by some open request, but the shape didn't match.
                EmailLinkError::Uncorrelated
            });
        };

        let req = open.get(&nonce).cloned().expect("candidate nonce is present");

        // 3. Timing window: expire it out so it cannot be retried.
        if now > req.expires_at {
            open.remove(&nonce);
            return Err(EmailLinkError::Expired);
        }

        // 4. Single-use: remove the request from the open set. Once removed it can
        //    never be correlated again, so a replay of the same forwarded link is
        //    inherently refused (as `Uncorrelated`).
        open.remove(&nonce);
        drop(open);

        // 5. Extract the one-time link / code.
        let url = extract_link(&email.body);
        let code = extract_code(&email.body);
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
}

/// Extract the first `http(s)` URL from an email body (the one-time login link).
fn extract_link(body: &str) -> Option<String> {
    let re = regex::Regex::new(r"https?://[^\s\)\]\}<>\x22']+").expect("valid regex");
    re.find(body).map(|m| m.as_str().trim_end_matches(['.', ',']).to_string())
}

/// Extract a 6-8 digit one-time code (the Anthropic cross-device shape), when the
/// body carries a code rather than a link.
fn extract_code(body: &str) -> Option<String> {
    let re = regex::Regex::new(r"\b(\d{6,8})\b").expect("valid regex");
    re.captures(body).map(|c| c[1].to_string())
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
/// polls the brokered inbound surface, correlates + authenticates + single-use-
/// consumes a forwarded link, audits (metadata only), and completes the login by
/// following the one-time link in the executor browser transport.
pub struct EmailLinkAuthenticator<'a, S: InboundEmailSource> {
    account: String,
    source: &'a S,
    store: &'a PendingLinkStore,
    policy: &'a AutonomyPolicy,
    login_requests: &'a dyn LoginRequestSink,
    audit: &'a dyn EmailLinkAuditSink,
}

impl<'a, S: InboundEmailSource> EmailLinkAuthenticator<'a, S> {
    /// Build the authenticator for `account`.
    pub fn new(
        account: impl Into<String>,
        source: &'a S,
        store: &'a PendingLinkStore,
        policy: &'a AutonomyPolicy,
        login_requests: &'a dyn LoginRequestSink,
        audit: &'a dyn EmailLinkAuditSink,
    ) -> Self {
        Self {
            account: account.into(),
            source,
            store,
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
    /// gate, poll, authenticate + correlate + single-use-consume, and audit. On a
    /// policy refusal a durable [`LoginRequest`] is raised (human fallback).
    pub fn resolve(&self, now: DateTime<Utc>) -> Result<ResolvedLink> {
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

        let email = self.source.poll().ok_or_else(|| {
            Error::LoginFlow("no forwarded email available on the inbound surface".into())
        })?;

        let resolved = self
            .store
            .consume_matching(&email, now)
            .map_err(|e| Error::LoginFlow(format!("email link refused: {e}")))?;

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
        let resolved = self.resolve(now)?;
        let url = resolved.url.ok_or_else(|| {
            Error::LoginFlow(
                "email carried a code, not a link; relay the code to the requester".into(),
            )
        })?;
        let page = transport.navigate(&url).await?;
        if page.has_testid("login-error") {
            return Err(Error::LoginFlow(
                "following the email link did not complete the login".into(),
            ));
        }
        let access_token =
            page.testid("minted-token").filter(|s| !s.is_empty()).ok_or_else(|| {
                Error::LoginFlow("email link followed but no credential was captured".into())
            })?;
        Ok(CapturedCredential {
            provider: "email".to_string(),
            access_token,
            expires_at: page.testid("token-expiry").filter(|s| !s.is_empty()),
            mint_count: page.testid("mint-count").and_then(|s| s.parse().ok()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbound_address_is_high_entropy_and_rotatable() {
        let a = InboundAddress::mint("acct", "in.agent-harbor.test");
        let b = a.rotate();
        assert_ne!(a.token, b.token, "rotation mints a fresh token");
        assert_eq!(a.token.len(), 64, "256-bit hex token");
        assert!(a.address().starts_with("login+"));
        assert!(a.address().ends_with("@in.agent-harbor.test"));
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
