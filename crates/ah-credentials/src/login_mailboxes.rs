// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Login mailboxes: the production [`InboundEmailSource`] behind the
//! credential-bearing `login-<token>` purpose (Credential-Automation **CM4**,
//! `specs/Email-Login-Link-Forwarding.md`).
//!
//! Purpose dispatch of inbound mail hands every message addressed to a
//! `login-<token>` mailbox to [`LoginMailboxes::deliver`]. The registry knows
//! which account each registered [`InboundAddress`] belongs to, so a message
//! reaches only the authenticator of that account
//! ([`LoginMailboxes::source`] feeds [`crate::email_link::EmailLinkAuthenticator`]).
//!
//! Mail is checked at the door, before anything is kept:
//!
//! - the recipient must be a registered login address (token **and** slug);
//! - the message must be authenticated and must correlate to an open,
//!   unexpired [`crate::email_link::PendingLinkRequest`] of that account
//!   ([`PendingLinkStore::peek_matching`]: sender allowlist, subject shape,
//!   window) — unsolicited mail is refused, not stored;
//! - at most one message is held per pending request, so a second delivery
//!   of the same login mail is refused while the first waits, and refused as
//!   uncorrelated once the first was consumed (single use).
//!
//! Held mail lives only in memory, is wiped when dropped
//! ([`InboundEmail`]'s `Drop`), and is discarded as soon as its pending request
//! is consumed or expires. The engine itself — correlation, single use,
//! timing, audit — stays in [`crate::email_link`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::email_link::{
    EmailLinkError, InboundAddress, InboundEmail, InboundEmailSource, PendingLinkStore,
};
use crate::inbound_address::{LoginToken, ParsedInboundAddress};

/// The registry of login addresses and the mail held for their accounts.
///
/// Shared (`Arc`) between purpose dispatch, which delivers into it, and the
/// credential broker, which registers addresses, opens pending requests in
/// [`Self::store`] and drains [`Self::source`].
#[derive(Debug)]
pub struct LoginMailboxes {
    store: Arc<PendingLinkStore>,
    state: Mutex<MailboxState>,
}

#[derive(Debug, Default)]
struct MailboxState {
    /// Registered login addresses by token.
    addresses: HashMap<LoginToken, InboundAddress>,
    /// Correlated mail waiting for its account's authenticator, oldest first,
    /// at most one per pending request.
    held: Vec<HeldMail>,
}

#[derive(Debug)]
struct HeldMail {
    account: String,
    nonce: Uuid,
    email: InboundEmail,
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
}

impl LoginDeliveryError {
    /// A stable, lowercase identifier for logs and audit records.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UnknownAddress => "unknown_login_address",
            Self::Duplicate => "duplicate",
            Self::Refused(err) => err.as_str(),
        }
    }
}

impl Default for LoginMailboxes {
    fn default() -> Self {
        Self::new(Arc::new(PendingLinkStore::new()))
    }
}

impl LoginMailboxes {
    /// Mailboxes correlating against `store`.
    pub fn new(store: Arc<PendingLinkStore>) -> Self {
        Self {
            store,
            state: Mutex::new(MailboxState::default()),
        }
    }

    /// The pending-request store deliveries are correlated against. Login
    /// drivers open their requests here.
    pub fn store(&self) -> &Arc<PendingLinkStore> {
        &self.store
    }

    /// Route mail for `address` to its account. Registering an address that
    /// is already registered replaces it.
    pub fn register(&self, address: InboundAddress) {
        self.lock().addresses.insert(address.token().clone(), address);
    }

    /// Stop routing mail for `address` (after a rotation, or when the account
    /// opts out). Returns whether it was registered.
    pub fn unregister(&self, address: &InboundAddress) -> bool {
        self.lock().addresses.remove(address.token()).is_some()
    }

    /// Accept `email`, addressed to `recipient`, for its account's
    /// authenticator — or refuse it (module documentation). `now` is the
    /// correlation time.
    pub fn deliver(
        &self,
        recipient: &ParsedInboundAddress,
        email: InboundEmail,
        now: DateTime<Utc>,
    ) -> Result<HeldLogin, LoginDeliveryError> {
        let mut state = self.lock();
        let account = recipient
            .token()
            .and_then(|token| state.addresses.get(token))
            .filter(|address| address.slug() == recipient.slug.as_ref())
            .map(|address| address.account().to_string())
            .ok_or(LoginDeliveryError::UnknownAddress)?;

        // Mail whose request is gone (consumed elsewhere, or expired) can no
        // longer be used: discard it before deciding about this one.
        state.held.retain(|held| self.store.is_live(held.nonce, now));

        let nonce = self.store.peek_matching(&account, &email, now)?;
        if state.held.iter().any(|held| held.nonce == nonce) {
            return Err(LoginDeliveryError::Duplicate);
        }
        state.held.push(HeldMail {
            account: account.clone(),
            nonce,
            email,
        });
        Ok(HeldLogin { account, nonce })
    }

    /// How many messages are currently held, across all accounts.
    pub fn held_count(&self) -> usize {
        self.lock().held.len()
    }

    /// The inbound source of `account`, for its
    /// [`crate::email_link::EmailLinkAuthenticator`].
    pub fn source(self: &Arc<Self>, account: impl Into<String>) -> LoginMailboxSource {
        LoginMailboxSource {
            mailboxes: Arc::clone(self),
            account: account.into(),
        }
    }

    /// Take the oldest held message of `account` whose pending request is
    /// still open, discarding held mail whose request is gone.
    fn take(&self, account: &str) -> Option<InboundEmail> {
        let mut state = self.lock();
        state.held.retain(|held| self.store.is_open(held.nonce));
        let index = state.held.iter().position(|held| held.account == account)?;
        Some(state.held.remove(index).email)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MailboxState> {
        // The state holds no invariant a panicking holder could break halfway
        // (every mutation is a single insert, remove or retain).
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One account's view of [`LoginMailboxes`]: the production
/// [`InboundEmailSource`] of the login-link authenticator.
#[derive(Debug, Clone)]
pub struct LoginMailboxSource {
    mailboxes: Arc<LoginMailboxes>,
    account: String,
}

impl InboundEmailSource for LoginMailboxSource {
    fn poll(&self) -> Option<InboundEmail> {
        self.mailboxes.take(&self.account)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbound_address::{AddressTemplate, UserSlug};
    use chrono::Duration;

    const SENDER: &str = "mail.anthropic.com";

    fn email(domain: Option<&str>) -> InboundEmail {
        InboundEmail {
            authenticated_domain: domain.map(str::to_string),
            from: format!("no-reply@{SENDER}"),
            subject: "Sign in to Claude".to_string(),
            body: "Open https://claude.ai/magic-link#abc to sign in.".to_string(),
            received_at: Utc::now(),
        }
    }

    fn setup() -> (Arc<LoginMailboxes>, InboundAddress, ParsedInboundAddress) {
        let template = AddressTemplate::for_mail_domain("mail.agent-harbor.test").unwrap();
        let address = InboundAddress::mint("acct", UserSlug::new("alice").ok(), &template).unwrap();
        let parsed = template.parse(address.address()).unwrap();
        let mailboxes = Arc::new(LoginMailboxes::default());
        mailboxes.register(address.clone());
        (mailboxes, address, parsed)
    }

    #[test]
    fn refuses_unregistered_and_wrong_slug_recipients() {
        let (mailboxes, address, parsed) = setup();
        let now = Utc::now();
        mailboxes
            .store()
            .open("acct", vec![SENDER.into()], None, Duration::minutes(5), now);

        let mut other_slug = parsed.clone();
        other_slug.slug = UserSlug::new("bob").ok();
        assert_eq!(
            mailboxes.deliver(&other_slug, email(Some(SENDER)), now),
            Err(LoginDeliveryError::UnknownAddress)
        );

        assert!(mailboxes.unregister(&address));
        assert_eq!(
            mailboxes.deliver(&parsed, email(Some(SENDER)), now),
            Err(LoginDeliveryError::UnknownAddress)
        );
        assert_eq!(mailboxes.held_count(), 0);
    }

    #[test]
    fn holds_one_message_per_pending_request_for_its_account_only() {
        let (mailboxes, _address, parsed) = setup();
        let now = Utc::now();
        assert_eq!(
            mailboxes.deliver(&parsed, email(Some(SENDER)), now),
            Err(LoginDeliveryError::Refused(EmailLinkError::Uncorrelated)),
            "nothing pending: unsolicited mail is not held"
        );
        // Another account's pending request does not make this mail solicited.
        mailboxes.store().open(
            "other",
            vec![SENDER.into()],
            None,
            Duration::minutes(5),
            now,
        );
        assert_eq!(
            mailboxes.deliver(&parsed, email(Some(SENDER)), now),
            Err(LoginDeliveryError::Refused(EmailLinkError::Uncorrelated))
        );

        let nonce =
            mailboxes
                .store()
                .open("acct", vec![SENDER.into()], None, Duration::minutes(5), now);
        assert_eq!(
            mailboxes.deliver(&parsed, email(None), now),
            Err(LoginDeliveryError::Refused(EmailLinkError::Unauthenticated))
        );
        let held = mailboxes.deliver(&parsed, email(Some(SENDER)), now).unwrap();
        assert_eq!(
            held,
            HeldLogin {
                account: "acct".into(),
                nonce
            }
        );
        assert_eq!(
            mailboxes.deliver(&parsed, email(Some(SENDER)), now),
            Err(LoginDeliveryError::Duplicate)
        );

        assert!(
            mailboxes.source("other").poll().is_none(),
            "scoped to the account"
        );
        let source = mailboxes.source("acct");
        assert!(source.poll().is_some());
        assert!(source.poll().is_none());
        assert_eq!(mailboxes.held_count(), 0);
    }

    #[test]
    fn held_mail_is_discarded_when_its_request_closes() {
        let (mailboxes, _address, parsed) = setup();
        let now = Utc::now();
        let nonce =
            mailboxes
                .store()
                .open("acct", vec![SENDER.into()], None, Duration::minutes(5), now);
        mailboxes.deliver(&parsed, email(Some(SENDER)), now).unwrap();
        // The request is consumed through another path: the held copy is
        // useless and must not linger.
        mailboxes
            .store()
            .consume_matching_for_account("acct", &email(Some(SENDER)), now)
            .unwrap();
        assert!(!mailboxes.store().is_open(nonce));
        assert!(mailboxes.source("acct").poll().is_none());
        assert_eq!(mailboxes.held_count(), 0);
    }

    #[test]
    fn expired_requests_refuse_and_purge() {
        let (mailboxes, _address, parsed) = setup();
        let now = Utc::now();
        mailboxes
            .store()
            .open("acct", vec![SENDER.into()], None, Duration::minutes(5), now);
        mailboxes.deliver(&parsed, email(Some(SENDER)), now).unwrap();
        let later = now + Duration::minutes(6);
        assert_eq!(
            mailboxes.deliver(&parsed, email(Some(SENDER)), later),
            Err(LoginDeliveryError::Refused(EmailLinkError::Expired))
        );
        assert_eq!(
            mailboxes.held_count(),
            0,
            "mail for the expired request was purged"
        );
    }
}
