// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Purpose dispatch: the consuming side of the inbound-mail seam
//! (`specs/Communication-Channels.md` §"Inbound email: agent mailboxes").
//!
//! [`InboundMailDispatcher`] drains the [`InboundMessageReceiver`] and routes
//! every accepted message **per envelope recipient**, independently:
//!
//! | Recipient                                  | Goes to                                  |
//! | ------------------------------------------ | ---------------------------------------- |
//! | `{slug}.login-<token>` (credential-bearing) | the login handler (`email_link`)         |
//! | `{slug}.{purpose}` (named purpose)          | the named-purpose handler (Email Channel) |
//! | invalid, foreign-domain, no mailboxes      | dropped                                  |
//! | no original recipient (IMAP)               | dropped                                  |
//!
//! A handler that finds no mailbox behind a well-formed address (an unknown
//! purpose or slug, a token nobody registered) drops it too. Every recipient,
//! delivered or dropped, produces one [`DispatchRecord`] for the
//! [`DispatchAudit`] sink — metadata only: no message content, no full
//! address and never a login token (login addresses are secrets).
//!
//! # Authentication gate
//!
//! Every purpose acts on message content (follows a login link, answers a
//! feedback request, starts work), so a recipient is handed to a handler only
//! when the message is authenticated **over its whole body**:
//! [`AcceptedInboundMessage::authenticated_domain`], an aligned DKIM signature
//! for the RFC5322.From domain. A message whose passing signature has a
//! body-length tag (`l=`) is treated as unauthenticated here, because the
//! content after the signed prefix could have been appended by anyone who
//! relayed it. Handlers add their own sender checks on top: the login handler
//! accepts only the sender domains the pending login expects, the Email Channel
//! only bound senders.
//!
//! # Discard
//!
//! The raw message is never persisted. It is borrowed by the handlers and, once
//! every recipient is dispatched, its buffer is wiped when the dispatcher holds
//! the only reference ([`discard`]). Credential-bearing content then exists only
//! in the login handler's in-memory hold, which wipes it when consumed or
//! expired.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Bytes;
use chrono::{DateTime, Utc};
use futures::FutureExt;
use serde::Serialize;
use zeroize::Zeroize;

use ah_credentials::inbound_address::ParsedInboundAddress;

use super::envelope::RecipientRoute;
use super::sink::{AcceptedInboundMessage, InboundMessageReceiver};

/// One recipient's share of an accepted message, as a handler sees it. Only
/// built for recipients that passed the authentication gate.
#[derive(Debug, Clone, Copy)]
pub struct MailboxDelivery<'a> {
    /// The parsed mailbox (slug and purpose).
    pub mailbox: &'a ParsedInboundAddress,
    /// The envelope recipient exactly as the adapter sent it.
    pub address: &'a str,
    /// The raw RFC 5322 message.
    pub raw: &'a [u8],
    /// The From domain authenticated over the whole message.
    pub authenticated_domain: &'a str,
    /// When the adapter's provider received the message.
    pub received_at: DateTime<Utc>,
}

/// What a handler did with a delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandlerOutcome {
    /// The handler took the message.
    Delivered,
    /// The handler refused it; a stable, lowercase reason code.
    Dropped(&'static str),
}

/// A handler failure: the message could not be processed. The text is
/// diagnostic metadata and must not carry message content or addresses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HandlerError(pub String);

/// Handles the deliveries of one kind of purpose.
#[async_trait]
pub trait PurposeHandler: Send + Sync {
    /// Process `delivery`.
    async fn handle(&self, delivery: &MailboxDelivery<'_>) -> Result<HandlerOutcome, HandlerError>;

    /// A message for `mailbox` was dropped before any handler because it did
    /// not authenticate (`reason`). The login handler records it in the
    /// mailbox's arrival record by its `From:` domain
    /// (`specs/Email-Login-Link-Forwarding.md` § 5, "Arrival record"); the
    /// default does nothing.
    async fn unauthenticated(
        &self,
        _mailbox: &ParsedInboundAddress,
        _from_domain: &str,
        _reason: &'static str,
    ) {
    }
}

/// The final outcome of one recipient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "status", content = "reason", rename_all = "snake_case")]
pub enum DispatchOutcome {
    /// A handler took the message.
    Delivered,
    /// The recipient was dropped; why (a stable, lowercase code).
    Dropped(&'static str),
    /// The handler failed (or panicked); other recipients are unaffected.
    HandlerFailed,
}

impl DispatchOutcome {
    /// The status as a stable code: `delivered`, the drop reason, or
    /// `handler_failed`.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Dropped(reason) => reason,
            Self::HandlerFailed => "handler_failed",
        }
    }
}

/// The audit record of one recipient: metadata only. There is no field for
/// the message content or the recipient address, and the purpose of a
/// credential-bearing mailbox is recorded as its name (`login`), never with its
/// token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DispatchRecord {
    /// The key id of the adapter that delivered the message, or the source
    /// for the other backends (`imap`, `relay:mailgun`, `relay:sendgrid`,
    /// `relay:postmark`).
    pub adapter_key_id: String,
    /// The delivery nonce, or the source's delivery id (`uid-<n>` for IMAP,
    /// a random id per relay webhook request).
    pub nonce: String,
    /// 1-based position of the recipient in the delivery.
    pub recipient_index: usize,
    /// How the address model read the recipient: `mailbox`, `invalid`,
    /// `foreign_domain`, `unconfigured`, or `missing` (the source named no
    /// original recipient).
    pub route: &'static str,
    /// The user slug, for a mailbox under a template with slugs.
    pub slug: Option<String>,
    /// The purpose name, for a mailbox (`login` for credential-bearing ones).
    pub purpose: Option<String>,
    /// The sender verdict: `authenticated`, `body_length_limited` or
    /// `unauthenticated`.
    pub verdict: &'static str,
    /// The RFC5322.From domain, when the message has exactly one.
    pub from_domain: Option<String>,
    /// When the adapter's provider received the message.
    pub received_at: DateTime<Utc>,
    /// What happened.
    pub outcome: DispatchOutcome,
}

/// Where dispatch records go.
#[async_trait]
pub trait DispatchAudit: Send + Sync {
    /// Record one recipient's outcome. Failures are the sink's to report;
    /// they never fail dispatch.
    async fn record(&self, record: &DispatchRecord);
}

/// Routes accepted inbound messages to purpose handlers (module
/// documentation).
pub struct InboundMailDispatcher {
    login: Arc<dyn PurposeHandler>,
    named: Arc<dyn PurposeHandler>,
    audit: Arc<dyn DispatchAudit>,
}

impl std::fmt::Debug for InboundMailDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboundMailDispatcher").finish_non_exhaustive()
    }
}

impl InboundMailDispatcher {
    /// A dispatcher sending credential-bearing `login-<token>` mailboxes to
    /// `login`, every named purpose to `named`, and every outcome to `audit`.
    pub fn new(
        login: Arc<dyn PurposeHandler>,
        named: Arc<dyn PurposeHandler>,
        audit: Arc<dyn DispatchAudit>,
    ) -> Self {
        Self {
            login,
            named,
            audit,
        }
    }

    /// Drain `receiver` until every queue handle is dropped, dispatching each
    /// message in turn on a background task. Messages are dispatched one at a
    /// time: a handler that takes long holds the queue (and, once the queue
    /// is full, the inbound API answers `503` and the adapter retries), so
    /// handlers should hand long work off. The login handler is in-memory;
    /// the Email Channel handler awaits its install's dispatcher.
    pub fn spawn(
        self: Arc<Self>,
        mut receiver: InboundMessageReceiver,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            while let Some(message) = receiver.recv().await {
                self.dispatch(message).await;
            }
            tracing::info!("inbound email: dispatch queue closed; dispatcher stopped");
        })
    }

    /// Dispatch `message` to each of its recipients, independently, then
    /// discard it. Returns the records written to the audit sink, in
    /// recipient order.
    pub async fn dispatch(&self, message: AcceptedInboundMessage) -> Vec<DispatchRecord> {
        let mut records = Vec::with_capacity(message.envelope_to.len());
        for (index, recipient) in message.envelope_to.iter().enumerate() {
            let record = self
                .dispatch_recipient(&message, index, &recipient.address, &recipient.route)
                .await;
            // Recipient addresses can carry login tokens: log metadata only.
            tracing::info!(
                key_id = %record.adapter_key_id,
                nonce = %record.nonce,
                recipient = record.recipient_index,
                route = record.route,
                purpose = ?record.purpose,
                verdict = record.verdict,
                outcome = record.outcome.code(),
                "inbound email: recipient dispatched"
            );
            self.audit.record(&record).await;
            records.push(record);
        }
        discard(message.raw);
        records
    }

    async fn dispatch_recipient(
        &self,
        message: &AcceptedInboundMessage,
        index: usize,
        address: &str,
        route: &RecipientRoute,
    ) -> DispatchRecord {
        let mut record = DispatchRecord {
            adapter_key_id: message.adapter_key_id.clone(),
            nonce: message.nonce.clone(),
            recipient_index: index + 1,
            route: route_label(route),
            slug: None,
            purpose: None,
            verdict: message.authentication.verdict_label(),
            from_domain: message.authentication.from_domain.clone(),
            received_at: message.received_at,
            outcome: DispatchOutcome::Dropped("unrouted"),
        };
        let mailbox = match route {
            RecipientRoute::Mailbox(mailbox) => mailbox,
            RecipientRoute::Invalid(_) => {
                record.outcome = DispatchOutcome::Dropped("invalid_address");
                return record;
            }
            RecipientRoute::ForeignDomain => {
                record.outcome = DispatchOutcome::Dropped("foreign_domain");
                return record;
            }
            RecipientRoute::Unconfigured => {
                record.outcome = DispatchOutcome::Dropped("no_inbound_mailboxes");
                return record;
            }
            RecipientRoute::Missing => {
                record.outcome = DispatchOutcome::Dropped("no_original_recipient");
                return record;
            }
        };
        record.slug = mailbox.slug.as_ref().map(|slug| slug.as_str().to_string());
        record.purpose = Some(mailbox.purpose_name().to_string());

        let Some(authenticated_domain) = message.authenticated_domain() else {
            let reason = if message.authentication.body_length_limited() {
                "body_length_limited"
            } else {
                "unauthenticated"
            };
            record.outcome = DispatchOutcome::Dropped(reason);
            if mailbox.token().is_some() {
                let from = message.authentication.from_domain.as_deref().unwrap_or_default();
                self.login.unauthenticated(mailbox, from, reason).await;
            }
            return record;
        };

        let handler = if mailbox.token().is_some() {
            &self.login
        } else {
            &self.named
        };
        let delivery = MailboxDelivery {
            mailbox,
            address,
            raw: &message.raw,
            authenticated_domain,
            received_at: message.received_at,
        };
        // A failing or panicking handler costs only its own recipient.
        record.outcome = match AssertUnwindSafe(handler.handle(&delivery)).catch_unwind().await {
            Ok(Ok(HandlerOutcome::Delivered)) => DispatchOutcome::Delivered,
            Ok(Ok(HandlerOutcome::Dropped(reason))) => DispatchOutcome::Dropped(reason),
            Ok(Err(err)) => {
                tracing::warn!(key_id = %message.adapter_key_id, nonce = %message.nonce, recipient = index + 1, error = %err, "inbound email: purpose handler failed");
                DispatchOutcome::HandlerFailed
            }
            Err(_) => {
                tracing::error!(key_id = %message.adapter_key_id, nonce = %message.nonce, recipient = index + 1, "inbound email: purpose handler panicked");
                DispatchOutcome::HandlerFailed
            }
        };
        record
    }
}

/// The audit label of a route.
fn route_label(route: &RecipientRoute) -> &'static str {
    match route {
        RecipientRoute::Mailbox(_) => "mailbox",
        RecipientRoute::Invalid(_) => "invalid",
        RecipientRoute::ForeignDomain => "foreign_domain",
        RecipientRoute::Unconfigured => "unconfigured",
        RecipientRoute::Missing => "missing",
    }
}

/// Release a raw message, wiping its buffer when this is the last reference.
///
/// The ingestion path moves the one buffer it read into the queue, so the
/// dispatcher normally holds it alone; a buffer still shared elsewhere is
/// left to its other owner and freed with it.
pub fn discard(raw: Bytes) {
    if let Ok(mut buffer) = raw.try_into_mut() {
        buffer.as_mut().zeroize();
    }
}

#[cfg(test)]
mod tests {
    //! Dispatcher-only behaviour the end-to-end tests
    //! (`tests/inbound_email_dispatch.rs`) cannot provoke through the
    //! production handlers: a handler that panics. The handlers here are
    //! fakes recording what reaches them, because the point is the
    //! dispatcher's isolation of one recipient from another.

    use std::sync::Mutex;

    use ah_bot_manager::{DmarcAlignment, MailAuthVerdict, MailAuthentication};
    use ah_credentials::inbound_address::AddressTemplate;

    use super::*;
    use crate::inbound_email::envelope::EnvelopeRecipient;

    struct PanicsOn(&'static str);

    #[async_trait]
    impl PurposeHandler for PanicsOn {
        async fn handle(
            &self,
            delivery: &MailboxDelivery<'_>,
        ) -> Result<HandlerOutcome, HandlerError> {
            if delivery.mailbox.purpose_name() == self.0 {
                panic!("handler bug");
            }
            Ok(HandlerOutcome::Delivered)
        }
    }

    #[derive(Default)]
    struct Records(Mutex<Vec<DispatchRecord>>);

    #[async_trait]
    impl DispatchAudit for Records {
        async fn record(&self, record: &DispatchRecord) {
            self.0.lock().unwrap().push(record.clone());
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_panicking_handler_costs_only_its_recipient() {
        let template = AddressTemplate::for_mail_domain("mail.example.test").unwrap();
        let audit = Arc::new(Records::default());
        let named = Arc::new(PanicsOn("broken"));
        let dispatcher = InboundMailDispatcher::new(named.clone(), named, audit.clone());
        let recipients = [
            "alice.broken@mail.example.test",
            "alice.manager@mail.example.test",
        ];
        let message = AcceptedInboundMessage {
            raw: Bytes::from_static(b"From: a@example.com\r\n\r\nbody"),
            envelope_to: recipients
                .iter()
                .map(|r| EnvelopeRecipient::route(r, Some(&template)))
                .collect(),
            envelope_from: None,
            received_at: Utc::now(),
            adapter_key_id: "k".to_string(),
            nonce: "n".to_string(),
            authentication: MailAuthentication {
                from_domain: Some("example.com".to_string()),
                dkim: Vec::new(),
                dmarc_policy: None,
                alignment: DmarcAlignment::Relaxed,
                verdict: MailAuthVerdict::Authenticated {
                    domain: "example.com".to_string(),
                    body_length_limited: false,
                },
            },
        };
        let records = dispatcher.dispatch(message).await;
        let outcomes: Vec<_> = records.iter().map(|r| r.outcome).collect();
        assert_eq!(
            outcomes,
            vec![DispatchOutcome::HandlerFailed, DispatchOutcome::Delivered]
        );
        assert_eq!(*audit.0.lock().unwrap(), records);
    }
}
