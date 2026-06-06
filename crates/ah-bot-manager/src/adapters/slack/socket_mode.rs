// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack-Chat M4: Socket Mode optional transport.
//!
//! Slack's [Socket Mode][slack-docs] is a WebSocket-based alternative
//! to the Events API webhook for tenants whose firewalls block inbound
//! HTTPS.  The transport delivers the same envelope shapes the Events
//! API webhook delivers; each envelope carries an `envelope_id` that
//! the receiver MUST ack within 3 seconds (Slack drops the connection
//! otherwise).
//!
//! [slack-docs]: https://api.slack.com/apis/socket-mode
//!
//! # M4 scope
//!
//! M4 SHIPS the abstraction + the in-memory mock so a supervisor can
//! be written and tested against the trait.  The real WebSocket
//! implementation backed by `slack-morphism` (or a hand-rolled tungstenite
//! client) lands when a tenant requests Socket Mode in production —
//! see the TODO on [`RealSocketModeTransport`].
//!
//! # Symmetry with the Events API path
//!
//! Critical invariant: the OUTBOUND path is identical regardless of
//! inbound transport.  A supervisor consuming envelopes from a
//! [`SocketModeTransport`] dispatches them through the same
//! [`crate::SlackApiClient::post_message`] code path that the webhook
//! handler uses.  The transport choice affects ONLY the ingress; the
//! [`crate::adapters::slack::events::parse_inbound`] parser, the
//! dispatcher, and the API client are all transport-agnostic.

use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

use super::client::SlackError;

/// Per-envelope acknowledgement payload.  Slack's Socket Mode protocol
/// expects a JSON `{"envelope_id": "..."}` ack within 3 s of delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketModeAck {
    /// The envelope id surfaced by the transport on delivery.
    pub envelope_id: String,
}

/// Slack-Chat M4: Socket Mode transport abstraction.
///
/// A transport delivers parsed envelopes (the inner `payload` field of
/// Slack's wrapper, identical in shape to an Events API `event_callback`
/// body) on a tokio mpsc channel.  The receiver acks each envelope by
/// calling [`SocketModeTransport::ack`] with the surfaced `envelope_id`.
///
/// Implementations:
/// - [`MockSocketModeTransport`] — in-memory channel, exposed via
///   [`MockSocketModeTransport::push`].  Used by the M4 test
///   `slack_socket_mode_transport`.
/// - [`RealSocketModeTransport`] — stub.  Returns `Err(NotImplemented)`
///   from every method.  A future PR replaces the stub with a
///   `slack-morphism`-backed WebSocket client when a tenant opts into
///   Socket Mode in production.
#[async_trait]
pub trait SocketModeTransport: Send + Sync {
    /// Subscribe to inbound envelopes.  Returns a channel of parsed
    /// JSON values, each one the inner `payload` of a Socket Mode
    /// frame (envelope_id is attached to the JSON under a top-level
    /// `__envelope_id__` key so the receiver can ack without a
    /// separate dispatch).
    async fn subscribe(&self) -> Result<mpsc::Receiver<serde_json::Value>, SlackError>;

    /// Ack a previously-delivered envelope.  Slack drops the
    /// connection if the ack doesn't arrive within 3 s.
    async fn ack(&self, envelope_id: &str) -> Result<(), SlackError>;
}

// ---------------------------------------------------------------------------
// Mock implementation
// ---------------------------------------------------------------------------

/// Channel capacity for the in-memory mock.  Larger than any test
/// scenario will need; back-pressure surfaces as a `push` error if it
/// ever overflows.
const MOCK_CHANNEL_CAPACITY: usize = 256;

/// Sentinel key for the envelope id attached to inbound payloads.
/// The receiver pulls this off before parsing the inner Slack
/// envelope, then calls [`SocketModeTransport::ack`] with it.
pub const SOCKET_MODE_ENVELOPE_ID_KEY: &str = "__envelope_id__";

/// In-process Socket Mode transport for tests and the dev push path.
///
/// State is cheaply cloneable (`Arc<Inner>`).  Tests script inbound
/// envelopes via [`MockSocketModeTransport::push`]; the supervisor
/// receives them on the channel returned by
/// [`SocketModeTransport::subscribe`].
#[derive(Debug, Clone, Default)]
pub struct MockSocketModeTransport {
    inner: Arc<MockInner>,
}

#[derive(Debug, Default)]
struct MockInner {
    /// Sender state + pre-subscribe buffer guarded by a single mutex.
    /// They must be inspected atomically: subscribe drains the buffer
    /// *and* installs the sender under one critical section, and push
    /// reads the sender *and* (if absent) appends to the buffer under
    /// the same lock. Splitting them across two mutexes previously
    /// exposed a lost-message race — subscribe could drain an empty
    /// buffer, push could observe `sender == None` and append, then
    /// subscribe could install the sender, leaving the envelope
    /// stranded in `pre_subscribe` forever.
    state: Mutex<MockSenderState>,
    /// Envelope ids the receiver has acked.  Tests inspect via
    /// [`MockSocketModeTransport::acks`].
    acks: Mutex<Vec<String>>,
    /// Auto-incrementing envelope id counter.
    next_envelope_id: Mutex<u64>,
}

#[derive(Debug, Default)]
struct MockSenderState {
    /// Sender half of the channel. Initialized lazily on first
    /// `subscribe`; pushes before `subscribe` are queued in
    /// `pre_subscribe`.
    sender: Option<mpsc::Sender<serde_json::Value>>,
    /// Buffered envelopes pushed before `subscribe` was called.
    pre_subscribe: Vec<serde_json::Value>,
}

impl MockSocketModeTransport {
    /// Construct a fresh mock transport.
    pub fn new() -> Self {
        Self::default()
    }

    /// Push a scripted inbound envelope.  The transport attaches a
    /// fresh envelope id (under the [`SOCKET_MODE_ENVELOPE_ID_KEY`]
    /// key) so the receiver knows what to ack.
    ///
    /// If [`SocketModeTransport::subscribe`] has been called, the
    /// envelope is dispatched to the channel.  Otherwise it is
    /// buffered and re-played on the next `subscribe`.
    pub fn push(&self, mut envelope: serde_json::Value) -> Result<String, SlackError> {
        let envelope_id = {
            let mut counter = self.inner.next_envelope_id.lock().expect("envelope id lock");
            *counter += 1;
            format!("env_{}", *counter)
        };
        if let serde_json::Value::Object(ref mut m) = envelope {
            m.insert(
                SOCKET_MODE_ENVELOPE_ID_KEY.to_string(),
                serde_json::Value::String(envelope_id.clone()),
            );
        }

        // Inspect the sender and (if needed) append to the pre-subscribe
        // buffer atomically: see the doc comment on `MockInner::state`
        // for the lost-message race we used to expose by splitting these
        // into two separate mutexes. Clone the `Sender` while we hold
        // the lock so we can release it before calling `try_send`
        // (which would otherwise hold the state lock across the call
        // and serialize all pushes on the test thread).
        let sender_opt = {
            let state = self.inner.state.lock().expect("state lock");
            state.sender.clone()
        };
        if let Some(sender) = sender_opt {
            sender
                .try_send(envelope)
                .map_err(|e| SlackError::Invalid(format!("socket-mode mock push failed: {e}")))?;
        } else {
            let mut state = self.inner.state.lock().expect("state lock");
            // Re-check under the lock: a subscribe call could have
            // installed the sender between our clone-snapshot above and
            // re-locking here. If so, route the envelope to the live
            // channel just like the fast path would, instead of leaving
            // it stranded in `pre_subscribe`.
            if let Some(sender) = state.sender.clone() {
                drop(state);
                sender.try_send(envelope).map_err(|e| {
                    SlackError::Invalid(format!("socket-mode mock push failed: {e}"))
                })?;
            } else {
                state.pre_subscribe.push(envelope);
            }
        }
        Ok(envelope_id)
    }

    /// Snapshot of envelope ids that have been acked.
    pub fn acks(&self) -> Vec<String> {
        self.inner.acks.lock().expect("acks lock").clone()
    }
}

#[async_trait]
impl SocketModeTransport for MockSocketModeTransport {
    async fn subscribe(&self) -> Result<mpsc::Receiver<serde_json::Value>, SlackError> {
        let (tx, rx) = mpsc::channel(MOCK_CHANNEL_CAPACITY);

        // Take the buffered envelopes *and* install the sender under a
        // single critical section so no concurrent push observes
        // `sender == None` while we have already drained `pre_subscribe`
        // (which would strand the envelope in the buffer forever — see
        // the doc comment on `MockInner::state`). The `tx.send` calls
        // happen outside the lock because they're async and we don't
        // want to hold the std mutex across an `await`.
        let buffered: Vec<serde_json::Value> = {
            let mut state = self.inner.state.lock().expect("state lock");
            let buffered = std::mem::take(&mut state.pre_subscribe);
            state.sender = Some(tx.clone());
            buffered
        };
        for env in buffered {
            tx.send(env)
                .await
                .map_err(|e| SlackError::Invalid(format!("socket-mode mock replay failed: {e}")))?;
        }
        Ok(rx)
    }

    async fn ack(&self, envelope_id: &str) -> Result<(), SlackError> {
        self.inner.acks.lock().expect("acks lock").push(envelope_id.to_string());
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Real implementation (stub)
// ---------------------------------------------------------------------------

/// Production Socket Mode transport (stub).
///
/// M4 ships the abstraction + the mock.  A real WebSocket client
/// implementation (likely backed by `slack-morphism`'s
/// `SlackClientSocketModeListener` or hand-rolled over `tokio-tungstenite`)
/// lands when a tenant opts into Socket Mode in production.  See the
/// initiative milestones doc for the rollout plan.
///
/// TODO(M5+): replace the body of `subscribe` / `ack` with a real
/// `apps.connections.open` → WebSocket pump using the tenant's
/// `xapp-` app-level token.  The token lives on
/// `chat_org_installs.install_metadata.app_level_token` once the
/// tenant admin has issued one.
pub struct RealSocketModeTransport {
    /// `xapp-...` app-level token used by the real WebSocket pump.
    /// Stored for the future implementation; the stub doesn't use it.
    #[allow(dead_code)]
    app_level_token: String,
}

impl RealSocketModeTransport {
    /// Construct a real transport bound to `app_level_token`.  Returns
    /// the stub for now; calls to [`SocketModeTransport::subscribe`] /
    /// [`SocketModeTransport::ack`] return `SlackError::Invalid` with a
    /// "not implemented" message until the WebSocket client lands.
    pub fn new(app_level_token: impl Into<String>) -> Self {
        Self {
            app_level_token: app_level_token.into(),
        }
    }
}

#[async_trait]
impl SocketModeTransport for RealSocketModeTransport {
    async fn subscribe(&self) -> Result<mpsc::Receiver<serde_json::Value>, SlackError> {
        Err(SlackError::Invalid(
            "RealSocketModeTransport::subscribe not implemented yet; \
             M4 ships the abstraction + the mock — the real WebSocket \
             pump lands when a tenant opts into Socket Mode."
                .to_string(),
        ))
    }

    async fn ack(&self, _envelope_id: &str) -> Result<(), SlackError> {
        Err(SlackError::Invalid(
            "RealSocketModeTransport::ack not implemented yet; \
             M4 ships the abstraction + the mock — the real WebSocket \
             pump lands when a tenant opts into Socket Mode."
                .to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn mock_push_then_subscribe_replays_buffered_envelope() {
        let mock = MockSocketModeTransport::new();
        let env_id = mock
            .push(json!({"type":"event_callback","event":{"type":"message"}}))
            .expect("push");
        assert!(env_id.starts_with("env_"));

        let mut rx = mock.subscribe().await.expect("subscribe");
        let envelope = rx.recv().await.expect("recv");
        assert_eq!(
            envelope.get(SOCKET_MODE_ENVELOPE_ID_KEY).and_then(|v| v.as_str()),
            Some(env_id.as_str())
        );
    }

    #[tokio::test]
    async fn mock_subscribe_then_push_delivers_to_channel() {
        let mock = MockSocketModeTransport::new();
        let mut rx = mock.subscribe().await.expect("subscribe");
        let env_id = mock
            .push(json!({"type":"event_callback","event":{"type":"app_mention"}}))
            .expect("push");

        let envelope = rx.recv().await.expect("recv");
        assert_eq!(
            envelope.get(SOCKET_MODE_ENVELOPE_ID_KEY).and_then(|v| v.as_str()),
            Some(env_id.as_str())
        );
    }

    #[tokio::test]
    async fn mock_ack_records_envelope_id() {
        let mock = MockSocketModeTransport::new();
        mock.ack("env_42").await.expect("ack");
        assert_eq!(mock.acks(), vec!["env_42"]);
    }

    #[tokio::test]
    async fn real_transport_subscribe_returns_not_implemented() {
        let real = RealSocketModeTransport::new("xapp-test");
        let err = real.subscribe().await.expect_err("stub must error");
        match err {
            SlackError::Invalid(msg) => assert!(msg.contains("not implemented")),
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn real_transport_ack_returns_not_implemented() {
        let real = RealSocketModeTransport::new("xapp-test");
        let err = real.ack("env_1").await.expect_err("stub must error");
        match err {
            SlackError::Invalid(msg) => assert!(msg.contains("not implemented")),
            other => panic!("unexpected error: {other:?}"),
        }
    }
}
