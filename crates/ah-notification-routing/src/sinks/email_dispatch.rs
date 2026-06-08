// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`EmailSendDispatch`] trait — the abstraction boundary between
//! the [`EmailSink`](crate::sinks::email::EmailSink) and the
//! in-tree Email-Channel adapter that ultimately speaks SMTP.
//!
//! ## Why a trait?
//!
//! The Email-Channel adapter lives in `ah-bot-manager`; its outbound
//! send path requires an `OrgInstall` looked up from
//! `ChatOrgInstallStore` (in `ah-bot-manager`) and an
//! `Arc<dyn EmailApiClient>` resolved per-row (in `ah-rest-server`'s
//! `email_inbound::EmailApiClientResolver`).  Calling that directly
//! from `ah-notification-routing` would create a cross-crate dep on
//! both `ah-bot-manager` and `ah-rest-server` and pull the whole
//! email-adapter graph into the notification crate.
//!
//! Instead, the notification-routing crate exposes the abstract
//! [`EmailSendDispatch`] trait + a [`ProductionEmailDispatch`] stub
//! that reports "no email install configured" on every send.  The
//! real production wiring lands in `ah-rest-server` (or wherever the
//! adapter + install-store can both be reached) as a separate impl of
//! this trait.  Tests use [`TestEmailDispatch`] (see
//! [`email_test_dispatch`](super::email_test_dispatch)) which records
//! every send call so the sink's behaviour can be asserted without a
//! real SMTP server.
//!
//! ## Honesty note: per-route `sink_config` plumbing
//!
//! The Notification-Routing spec describes a per-route `sink_config`
//! JSON object that names the `email_install_id` and
//! `recipient_address`.  The router's current shape does NOT thread
//! the matched route's `sink_config` into `Sink::deliver` (the trait
//! signature is `deliver(&self, notif, delivery)`).  A.5 sticks to the
//! existing trait shape and instead carries the per-sink defaults via
//! the dispatch trait — operators wire one `EmailSink` per install
//! and the route just selects the sink by kind.  When the router
//! grows route-aware delivery (likely alongside the response state
//! machine in A.6), this trait gains a `sink_config` parameter and the
//! sink reads `email_install_id` / `recipient_address` overrides per
//! delivery.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Errors returned by [`EmailSendDispatch`] methods.
#[derive(Debug, thiserror::Error)]
pub enum EmailDispatchError {
    /// The dispatch backend is configured but currently unavailable
    /// (SMTP server down, OAuth token expired, install not found).
    /// The sink maps this to a transient sink error.
    #[error("email dispatch unavailable: {0}")]
    Unavailable(String),
    /// The dispatch backend refused the send (invalid address, payload
    /// rejected, install revoked).  The sink maps this to a sink
    /// rejection.
    #[error("email dispatch rejected send: {0}")]
    Rejected(String),
    /// Anything else.
    #[error("internal email dispatch error: {0}")]
    Internal(String),
}

/// A single outbound email about to be sent by the dispatch backend.
///
/// Carries every header the threading invariants depend on
/// (`In-Reply-To` + `References`) plus optional html alternative body
/// for sinks that want to surface rich content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundEmailMessage {
    /// `From:` — when `None`, the dispatch backend picks the install's
    /// default bot mailbox.
    pub from: Option<String>,
    /// `To:` recipient (single recipient at A.5; multi-recipient
    /// fanout is route-level).
    pub to: String,
    /// `Subject:` (already prefixed if applicable).
    pub subject: String,
    /// `text/plain` body.
    pub text_body: String,
    /// Optional `text/html` alternative body.
    pub html_body: Option<String>,
    /// `In-Reply-To:` — the Message-ID of the email we're replying to,
    /// derived from the notification's `correlation_id` when present.
    pub in_reply_to: Option<String>,
    /// `References:` chain — the prior Message-IDs in this thread.
    /// The dispatch backend wraps each id in `<...>` per RFC 5322.
    #[serde(default)]
    pub references: Vec<String>,
    /// Notification id (stringified UUID) — the dispatch backend may
    /// surface this in audit logs or use it to derive a stable
    /// Message-ID.
    pub notification_id: String,
    /// Delivery id (stringified UUID).
    pub delivery_id: String,
    /// Tenant id the install belongs to.
    pub tenant_id: String,
    /// Correlation id the notification carries, when set.  Used by the
    /// dispatch backend to look up the prior Message-ID for threading.
    pub correlation_id: Option<String>,
}

/// Stable receipt the dispatch backend returns from
/// [`EmailSendDispatch::send_email`].  Carries the assigned Message-ID
/// so subsequent notifications with the same `correlation_id` can
/// reference it for threading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailSendReceipt {
    /// The assigned RFC 5322 Message-ID (without `<>` wrapping).
    pub message_id: String,
}

/// Dispatch surface the [`EmailSink`](crate::sinks::email::EmailSink)
/// consults to send an outbound email.  Tests stub this with a
/// [`TestEmailDispatch`](super::email_test_dispatch::TestEmailDispatch);
/// production wires an impl that talks to `ah-bot-manager`'s
/// `EmailApiClient` against a real (or Mailpit) SMTP listener.
#[async_trait]
pub trait EmailSendDispatch: Send + Sync {
    /// Send the given outbound message.  Returns the assigned
    /// Message-ID so the caller can record it for threading.
    async fn send_email(
        &self,
        message: OutboundEmailMessage,
    ) -> Result<EmailSendReceipt, EmailDispatchError>;

    /// Look up the prior Message-ID for `correlation_id`, if any.  The
    /// sink calls this BEFORE `send_email` so it can fill in the
    /// `in_reply_to` + `references` headers.  Returning `Ok(None)`
    /// means "no prior message known"; the sink then sends a
    /// thread-root email.
    async fn lookup_thread_root(
        &self,
        tenant_id: &str,
        correlation_id: &str,
    ) -> Result<Option<String>, EmailDispatchError>;

    /// Quick health probe used by the sink's `is_available()`.  Default
    /// impl returns `true`; production may proxy this to the SMTP
    /// transport.
    async fn is_available(&self) -> bool {
        true
    }
}

// ============================================================================
// ProductionEmailDispatch
// ============================================================================

/// Default production dispatch.
///
/// **A.5 honesty note**: this implementation reports every
/// `send_email` call as `Unavailable("no email install configured")`
/// because the real Email-Channel adapter lives in `ah-bot-manager` and
/// `ah-rest-server` and would create a cross-crate dependency cycle if
/// pulled into `ah-notification-routing` directly.  Tests use
/// [`TestEmailDispatch`](super::email_test_dispatch::TestEmailDispatch);
/// the production wiring is expected to land in `ah-rest-server` as a
/// concrete impl of [`EmailSendDispatch`] (analogous to how
/// `email_inbound::ProductionEmailDispatcher` lives there for the
/// inbound side).
///
/// In practice this means:
///   * Routes pointing at `SinkKind::Email` currently report
///     `Unavailable` for every delivery, and the router falls through
///     to the next sink in the chain (typically `WebUiInbox`).
///   * Integration tests for A.5 wire a `TestEmailDispatch` that
///     records the send calls so the sink's behaviour can be asserted
///     without depending on a real Email-Channel install.
pub struct ProductionEmailDispatch {
    /// `true` when the dispatch backend should report itself available
    /// at the `is_available()` probe.  The stub backend is "available"
    /// in the sense that it doesn't error — it just always reports
    /// "no install configured" from `send_email`.
    available: bool,
}

impl Default for ProductionEmailDispatch {
    fn default() -> Self {
        Self { available: true }
    }
}

impl ProductionEmailDispatch {
    /// Construct the default no-install stub.
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a dispatch with a fixed availability reading.  Only
    /// useful for diagnostics.
    pub fn with_availability(available: bool) -> Self {
        Self { available }
    }
}

#[async_trait]
impl EmailSendDispatch for ProductionEmailDispatch {
    async fn send_email(
        &self,
        _message: OutboundEmailMessage,
    ) -> Result<EmailSendReceipt, EmailDispatchError> {
        Err(EmailDispatchError::Unavailable(
            "production email dispatch has no install wired yet; A.5 ships only \
             the no-install stub.  Use TestEmailDispatch for integration tests, \
             or implement EmailSendDispatch in ah-rest-server against \
             ChatOrgInstallStore + EmailApiClient."
                .to_string(),
        ))
    }

    async fn lookup_thread_root(
        &self,
        _tenant_id: &str,
        _correlation_id: &str,
    ) -> Result<Option<String>, EmailDispatchError> {
        Ok(None)
    }

    async fn is_available(&self) -> bool {
        self.available
    }
}
