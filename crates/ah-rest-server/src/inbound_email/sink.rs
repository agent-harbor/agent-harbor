// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The seam between inbound-mail ingestion and purpose dispatch.
//!
//! Ingestion (the inbound message API, the relay webhooks and the IMAP
//! source) authenticates the request or source, verifies DKIM / DMARC alignment and routes the
//! envelope recipients through the address model, then hands one
//! [`AcceptedInboundMessage`] to an [`InboundMessageSink`]. Purpose dispatch —
//! `login-<token>` to the `email_link` correlation engine, feedback replies
//! and manager purposes to the Email Channel handlers — consumes it on the
//! other side and is not part of ingestion
//! (`specs/Communication-Channels.md` §"Inbound email: agent mailboxes").
//!
//! The default sink is [`InboundMessageQueue`], a bounded in-process queue: the
//! dispatcher takes its [`InboundMessageReceiver`] once and drains it. A full
//! or closed queue makes delivery fail with [`SinkError::Unavailable`], which
//! the API answers `503` so the adapter retries later.

use std::fmt;

use async_trait::async_trait;
use axum::body::Bytes;
use chrono::{DateTime, Utc};
use tokio::sync::mpsc;

use ah_bot_manager::MailAuthentication;

use super::envelope::EnvelopeRecipient;

/// Default capacity of the in-process queue.
pub const DEFAULT_QUEUE_CAPACITY: usize = 256;

/// A message that passed request authentication and sender verification,
/// ready for purpose dispatch.
///
/// `Debug` prints sizes and metadata, never the message bytes, which can carry
/// a one-time login link.
#[derive(Clone)]
pub struct AcceptedInboundMessage {
    /// The raw RFC 5322 message, byte-for-byte as received.
    pub raw: Bytes,
    /// The envelope recipients in the order received, with their routes.
    pub envelope_to: Vec<EnvelopeRecipient>,
    /// The envelope sender, `None` for the null reverse-path. Informational.
    pub envelope_from: Option<String>,
    /// When the adapter's provider received the message.
    pub received_at: DateTime<Utc>,
    /// The key id of the adapter that delivered the message; for the relay
    /// webhooks and the IMAP source, the source (`relay:<provider>`, `imap`).
    pub adapter_key_id: String,
    /// The delivery nonce (unique per adapter key); for the other sources,
    /// their delivery id.
    pub nonce: String,
    /// The sender-authentication result (DKIM / DMARC alignment).
    pub authentication: MailAuthentication,
}

impl AcceptedInboundMessage {
    /// The DKIM-authenticated From domain, or `None` when the message is not
    /// authenticated.
    pub fn authenticated_domain(&self) -> Option<&str> {
        self.authentication.authenticated_domain()
    }
}

impl fmt::Debug for AcceptedInboundMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcceptedInboundMessage")
            .field("raw_len", &self.raw.len())
            .field("envelope_to", &self.envelope_to.len())
            .field("received_at", &self.received_at)
            .field("adapter_key_id", &self.adapter_key_id)
            .field("nonce", &self.nonce)
            .field("authenticated_domain", &self.authenticated_domain())
            .finish_non_exhaustive()
    }
}

/// Why a sink could not take a message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SinkError {
    /// The dispatcher cannot take the message now (queue full or closed);
    /// the sender should retry.
    #[error("inbound message dispatch is unavailable: {0}")]
    Unavailable(String),
}

/// Takes accepted inbound messages for purpose dispatch.
#[async_trait]
pub trait InboundMessageSink: Send + Sync {
    /// Take ownership of `message`. An error means the message was not taken
    /// and the sender should retry.
    async fn deliver(&self, message: AcceptedInboundMessage) -> Result<(), SinkError>;
}

/// A bounded in-process queue implementing [`InboundMessageSink`].
#[derive(Debug, Clone)]
pub struct InboundMessageQueue {
    sender: mpsc::Sender<AcceptedInboundMessage>,
}

/// The consuming end of an [`InboundMessageQueue`].
#[derive(Debug)]
pub struct InboundMessageReceiver {
    receiver: mpsc::Receiver<AcceptedInboundMessage>,
}

impl InboundMessageQueue {
    /// A queue holding at most `capacity` undispatched messages (at least
    /// one), and its receiver.
    pub fn new(capacity: usize) -> (Self, InboundMessageReceiver) {
        let (sender, receiver) = mpsc::channel(capacity.max(1));
        (Self { sender }, InboundMessageReceiver { receiver })
    }
}

#[async_trait]
impl InboundMessageSink for InboundMessageQueue {
    async fn deliver(&self, message: AcceptedInboundMessage) -> Result<(), SinkError> {
        // try_send: a request never waits on a slow dispatcher; a full queue
        // is back-pressure the adapter handles by retrying.
        self.sender.try_send(message).map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => SinkError::Unavailable("queue full".to_string()),
            mpsc::error::TrySendError::Closed(_) => {
                SinkError::Unavailable("dispatcher stopped".to_string())
            }
        })
    }
}

impl InboundMessageReceiver {
    /// Wait for the next message; `None` once every queue handle is dropped.
    pub async fn recv(&mut self) -> Option<AcceptedInboundMessage> {
        self.receiver.recv().await
    }

    /// Take the next message if one is queued.
    pub fn try_recv(&mut self) -> Option<AcceptedInboundMessage> {
        self.receiver.try_recv().ok()
    }
}
