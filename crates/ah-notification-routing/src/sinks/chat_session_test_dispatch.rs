// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test double for [`ChatSessionDispatch`].
//!
//! The dispatch trait gates the
//! [`ChatSessionSink`](crate::sinks::chat_session::ChatSessionSink) from
//! the rest-server's manager-agent session machinery.  Integration tests
//! need to assert what the sink would have injected without actually
//! booting a manager agent, so `TestChatSessionDispatch` records every
//! inject + retract call into shared `Mutex`-protected vectors that
//! tests can read back.
//!
//! Lives at module path `ah_notification_routing::sinks::chat_session_test_dispatch`
//! and is gated behind `#[cfg(any(test, feature = "test-support"))]` — the
//! crate does not advertise a `test-support` feature yet, so for now this
//! is `pub(crate)` for the in-crate unit tests and re-exported for the
//! integration tests via the crate's public surface.

use super::chat_session_dispatch::{
    ActiveSession, ChatSessionDispatch, DispatchError, InjectedMessage, MessageRef,
};
use async_trait::async_trait;
use std::sync::Mutex;

/// Records all inject + retract calls for inspection by tests.
///
/// Tests pre-seed the active-session map via [`Self::set_active_session`]
/// and then call [`Self::injected`] / [`Self::retracted`] after a publish
/// to assert on what the sink would have done.
#[derive(Default)]
pub struct TestChatSessionDispatch {
    /// `(tenant_id, user_id) -> ActiveSession`.  When the entry is
    /// missing or `None`, `active_session` returns `Ok(None)`.
    sessions: Mutex<std::collections::HashMap<(String, String), Option<ActiveSession>>>,
    injected: Mutex<Vec<InjectedMessage>>,
    retracted: Mutex<Vec<MessageRef>>,
    /// Counter incremented on each `inject_message` so the returned
    /// `MessageRef.message_id` is deterministic and unique.
    counter: Mutex<u64>,
    /// Optional forced override for `is_available()`.  Defaults to
    /// `true`.
    available: Mutex<bool>,
    /// When set, `active_session()` returns this error instead of
    /// performing the map lookup.  Useful for tests that exercise the
    /// `Unavailable` → router-fallback path against a transport-level
    /// failure rather than a "no active session" reading.
    forced_active_error: Mutex<Option<String>>,
}

impl TestChatSessionDispatch {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(Default::default()),
            injected: Mutex::new(Vec::new()),
            retracted: Mutex::new(Vec::new()),
            counter: Mutex::new(0),
            available: Mutex::new(true),
            forced_active_error: Mutex::new(None),
        }
    }

    /// Pre-seed an active session for `(tenant_id, user_id)`.  Pass
    /// `None` to explicitly model "no active session".
    pub fn set_active_session(
        &self,
        tenant_id: &str,
        user_id: &str,
        session: Option<ActiveSession>,
    ) {
        let mut g = self.sessions.lock().expect("sessions lock");
        g.insert((tenant_id.to_string(), user_id.to_string()), session);
    }

    /// Snapshot the messages recorded so far via `inject_message`.
    pub fn injected(&self) -> Vec<InjectedMessage> {
        self.injected.lock().expect("injected lock").clone()
    }

    /// Snapshot the messages recorded so far via `retract_message`.
    pub fn retracted(&self) -> Vec<MessageRef> {
        self.retracted.lock().expect("retracted lock").clone()
    }

    /// Force the `is_available()` reading.  Defaults to `true`.
    pub fn set_available(&self, value: bool) {
        *self.available.lock().expect("available lock") = value;
    }

    /// Force `active_session()` to return a transport-level error
    /// instead of the normal map-lookup behavior.
    pub fn force_active_session_error(&self, message: &str) {
        *self.forced_active_error.lock().expect("forced lock") = Some(message.to_string());
    }
}

#[async_trait]
impl ChatSessionDispatch for TestChatSessionDispatch {
    async fn active_session(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Option<ActiveSession>, DispatchError> {
        if let Some(err) = self.forced_active_error.lock().expect("forced lock").clone() {
            return Err(DispatchError::Unavailable(err));
        }
        let g = self.sessions.lock().expect("sessions lock");
        Ok(g.get(&(tenant_id.to_string(), user_id.to_string())).cloned().flatten())
    }

    async fn inject_message(
        &self,
        session: &ActiveSession,
        message: InjectedMessage,
    ) -> Result<MessageRef, DispatchError> {
        let mut counter = self.counter.lock().expect("counter lock");
        *counter += 1;
        let message_id = format!("test-msg-{}", *counter);
        self.injected.lock().expect("injected lock").push(message);
        Ok(MessageRef {
            session_id: session.session_id.clone(),
            message_id,
        })
    }

    async fn retract_message(&self, message_ref: &MessageRef) -> Result<(), DispatchError> {
        self.retracted.lock().expect("retracted lock").push(message_ref.clone());
        Ok(())
    }

    async fn is_available(&self) -> bool {
        *self.available.lock().expect("available lock")
    }
}
