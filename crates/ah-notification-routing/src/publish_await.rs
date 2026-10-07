// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Oneshot bookkeeping for [`NotificationRouter::publish_and_await`].
//!
//! See `specs/Notification-Routing.md` § "Rust API for Sources"
//! and the architecture sketch at `src/ ... publish_await.rs // oneshot
//! bookkeeping for publish_and_await`.
//!
//! ## Lifecycle
//!
//! 1. A source calls [`crate::router::NotificationRouter::publish_and_await`].
//!    The router constructs a [`tokio::sync::oneshot`] channel and inserts
//!    the sender into the [`PendingAwaitRegistry`] keyed by
//!    [`NotificationId`].
//! 2. The router calls `publish()` to persist + dispatch the notification.
//! 3. The router awaits the receiver under `tokio::time::timeout` bounded
//!    by `expires_at - now()`.  On timeout it removes the entry from the
//!    registry and the parent caller sees [`crate::router::RouterError::Timeout`].
//! 4. When the `/respond` REST handler accepts a response for the
//!    notification, it calls [`PendingAwaitRegistry::take`] to fish the
//!    sender out of the registry, populates a [`ResolvedNotification`]
//!    from the freshly-recorded delivery, and sends it through the
//!    oneshot.
//! 5. The TTL reaper also calls [`PendingAwaitRegistry::cancel`] when it
//!    transitions a notification to `Expired` so the awaiter wakes up
//!    immediately rather than waiting for the timeout window to close.
//!
//! The registry is `Arc`-shared between the [`crate::router::BasicNotificationRouter`]
//! (which inserts senders) and the response REST handler (which takes
//! them).  Both call into the same `Mutex`-guarded `HashMap` so the
//! handoff is race-free even when the response arrives microseconds
//! after publish returns.

use crate::model::NotificationId;
use crate::router::ResolvedNotification;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

/// Cause of a [`PendingAwaitRegistry::cancel`] call.  Surfaced to the
/// awaiter so `publish_and_await` can map it to the right
/// [`crate::router::RouterError`] variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AwaitCancellation {
    /// The notification's `expires_at` elapsed; the TTL reaper cancelled
    /// the await.
    Expired,
    /// The notification transitioned to `Failed` (every delivery failed
    /// or the router could not select any sink).
    Failed(String),
    /// The notification was reassigned to a new recipient; the original
    /// awaiter is released so it can re-issue if needed.
    Reassigned,
}

/// Shared registry of in-flight `publish_and_await` resolvers.  Cheap to
/// clone (`Arc` around a `Mutex<HashMap>`).
#[derive(Clone, Default)]
pub struct PendingAwaitRegistry {
    inner: Arc<Mutex<HashMap<NotificationId, oneshot::Sender<AwaitOutcome>>>>,
}

/// Payload sent on the oneshot when a `publish_and_await` resolves.
#[derive(Debug)]
pub enum AwaitOutcome {
    /// The notification resolved with a response.
    Resolved(Box<ResolvedNotification>),
    /// The notification was cancelled (TTL expired, failed, reassigned).
    Cancelled(AwaitCancellation),
}

impl PendingAwaitRegistry {
    /// Build an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a fresh oneshot for `id` and return the matching
    /// receiver.  If an entry already exists for the id (shouldn't
    /// happen — notification ids are UUIDv7) the prior sender is
    /// dropped, which surfaces as `RecvError` on the prior awaiter.
    pub fn insert(&self, id: NotificationId) -> oneshot::Receiver<AwaitOutcome> {
        let (tx, rx) = oneshot::channel();
        let mut g = self.inner.lock().expect("PendingAwaitRegistry mutex poisoned");
        g.insert(id, tx);
        rx
    }

    /// Take the sender out of the registry (so subsequent attempts to
    /// resolve the same id are no-ops).  Returns `None` when no
    /// awaiter is registered for `id`.
    pub fn take(&self, id: NotificationId) -> Option<oneshot::Sender<AwaitOutcome>> {
        let mut g = self.inner.lock().expect("PendingAwaitRegistry mutex poisoned");
        g.remove(&id)
    }

    /// Put back a sender taken with [`Self::take`], so a later resolution can
    /// still reach its awaiter.
    ///
    /// A resolver that takes the sender before committing a decision (so that
    /// nothing else answers the awaiter in the meantime) calls this when it ends
    /// up not resolving. A sender whose awaiter has gone away is dropped, and an
    /// entry registered for `id` in the meantime is kept: it belongs to a newer
    /// awaiter.
    pub fn restore(&self, id: NotificationId, sender: oneshot::Sender<AwaitOutcome>) {
        if sender.is_closed() {
            return;
        }
        let mut g = self.inner.lock().expect("PendingAwaitRegistry mutex poisoned");
        g.entry(id).or_insert(sender);
    }

    /// Send the resolved notification through the oneshot.  Returns
    /// `true` when an awaiter was present and the send succeeded;
    /// `false` when no awaiter was registered (the publish was
    /// fire-and-forget, not `publish_and_await`).
    pub fn resolve(&self, id: NotificationId, resolved: ResolvedNotification) -> bool {
        match self.take(id) {
            Some(tx) => tx.send(AwaitOutcome::Resolved(Box::new(resolved))).is_ok(),
            None => false,
        }
    }

    /// Cancel the in-flight await with `cause`.  Used by the TTL reaper
    /// and the reassign handler.
    pub fn cancel(&self, id: NotificationId, cause: AwaitCancellation) -> bool {
        match self.take(id) {
            Some(tx) => tx.send(AwaitOutcome::Cancelled(cause)).is_ok(),
            None => false,
        }
    }

    /// Number of in-flight awaiters; primarily for tests + diagnostics.
    pub fn len(&self) -> usize {
        let g = self.inner.lock().expect("PendingAwaitRegistry mutex poisoned");
        g.len()
    }

    /// `true` when no awaiter is currently registered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// True when an awaiter is currently registered for `id`.  Lets the
    /// `/respond` handler decide whether to bother building the
    /// [`ResolvedNotification`] (it's still useful even when no awaiter
    /// is present — the state machine records the response either way —
    /// but skipping the build saves allocations on the common
    /// fire-and-forget path).
    pub fn has_awaiter(&self, id: NotificationId) -> bool {
        let g = self.inner.lock().expect("PendingAwaitRegistry mutex poisoned");
        g.contains_key(&id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ContentFormat, Notification, NotificationKind, NotificationPayload, NotificationRecipient,
        NotificationSource, NotificationState, ResponsePayload, Urgency,
    };
    use chrono::Utc;
    use uuid::Uuid;

    fn dummy_notification(id: NotificationId) -> Notification {
        Notification {
            id,
            org_id: "t".to_string(),
            recipient: NotificationRecipient::User("u".to_string()),
            kind: NotificationKind::General,
            urgency: Urgency::Low,
            source: NotificationSource::Infrastructure {
                component: "tests".to_string(),
            },
            trust: crate::model::Trust::Substrate,
            payload: NotificationPayload {
                title: "x".to_string(),
                body: None,
                body_format: ContentFormat::Text,
                attachments: vec![],
                extras: serde_json::Value::Null,
            },
            expect_response: true,
            response_schema: None,
            state: NotificationState::AwaitingResponse,
            created_at: Utc::now(),
            expires_at: None,
            completed_at: None,
            correlation_id: None,
            idempotency_key: None,
        }
    }

    #[tokio::test]
    async fn insert_then_resolve_delivers_payload() {
        let reg = PendingAwaitRegistry::new();
        let id = Uuid::now_v7();
        let rx = reg.insert(id);
        assert_eq!(reg.len(), 1);
        let resolved = ResolvedNotification {
            notification: dummy_notification(id),
            response: ResponsePayload::Acknowledge,
            responded_via_sink: "webui_inbox".to_string(),
            responded_at: Utc::now(),
        };
        assert!(reg.resolve(id, resolved.clone()));
        let out = rx.await.expect("oneshot");
        match out {
            AwaitOutcome::Resolved(r) => {
                assert_eq!(*r, resolved);
            }
            AwaitOutcome::Cancelled(_) => panic!("expected resolved, got cancelled"),
        }
        assert_eq!(reg.len(), 0);
    }

    #[tokio::test]
    async fn a_restored_sender_still_reaches_its_awaiter() {
        let reg = PendingAwaitRegistry::new();
        let id = Uuid::now_v7();
        let rx = reg.insert(id);
        let taken = reg.take(id).expect("registered sender");
        assert!(!reg.has_awaiter(id), "a taken sender is not registered");
        reg.restore(id, taken);
        assert!(
            reg.has_awaiter(id),
            "the restored sender is registered again"
        );
        let resolved = ResolvedNotification {
            notification: dummy_notification(id),
            response: ResponsePayload::Acknowledge,
            responded_via_sink: "webui_inbox".to_string(),
            responded_at: Utc::now(),
        };
        assert!(reg.resolve(id, resolved.clone()));
        match rx.await.expect("oneshot") {
            AwaitOutcome::Resolved(r) => assert_eq!(*r, resolved),
            AwaitOutcome::Cancelled(_) => panic!("expected resolved, got cancelled"),
        }

        // A sender whose awaiter is gone is dropped, not registered.
        let gone = Uuid::now_v7();
        let rx = reg.insert(gone);
        let taken = reg.take(gone).expect("registered sender");
        drop(rx);
        reg.restore(gone, taken);
        assert!(!reg.has_awaiter(gone));

        // A newer registration for the same id is kept.
        let newer = Uuid::now_v7();
        let _old_rx = reg.insert(newer);
        let old = reg.take(newer).expect("registered sender");
        let mut new_rx = reg.insert(newer);
        reg.restore(newer, old);
        assert!(reg.cancel(newer, AwaitCancellation::Reassigned));
        assert!(matches!(
            new_rx.try_recv(),
            Ok(AwaitOutcome::Cancelled(AwaitCancellation::Reassigned))
        ));
    }

    #[tokio::test]
    async fn cancel_then_resolve_is_noop() {
        let reg = PendingAwaitRegistry::new();
        let id = Uuid::now_v7();
        let rx = reg.insert(id);
        assert!(reg.cancel(id, AwaitCancellation::Expired));
        let out = rx.await.expect("oneshot");
        match out {
            AwaitOutcome::Cancelled(AwaitCancellation::Expired) => {}
            other => panic!("expected Cancelled(Expired), got {other:?}"),
        }
        // No awaiter left → resolve returns false.
        let resolved = ResolvedNotification {
            notification: dummy_notification(id),
            response: ResponsePayload::Acknowledge,
            responded_via_sink: "webui_inbox".to_string(),
            responded_at: Utc::now(),
        };
        assert!(!reg.resolve(id, resolved));
    }

    #[tokio::test]
    async fn resolve_without_awaiter_returns_false() {
        let reg = PendingAwaitRegistry::new();
        let id = Uuid::now_v7();
        let resolved = ResolvedNotification {
            notification: dummy_notification(id),
            response: ResponsePayload::Acknowledge,
            responded_via_sink: "webui_inbox".to_string(),
            responded_at: Utc::now(),
        };
        assert!(!reg.resolve(id, resolved));
        assert!(reg.is_empty());
    }
}
