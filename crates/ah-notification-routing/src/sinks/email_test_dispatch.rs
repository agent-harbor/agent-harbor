// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test double for [`EmailSendDispatch`].
//!
//! The dispatch trait gates the
//! [`EmailSink`](crate::sinks::email::EmailSink) from the Email-Channel
//! adapter.  Integration tests need to assert what the sink would have
//! sent without booting a real SMTP server (Mailpit may not be
//! available in every dev / CI environment — see the integration test
//! at `crates/ah-rest-server/tests/notification_email_sink.rs` for the
//! availability check + fallback path).
//!
//! `TestEmailDispatch` records every `send_email` call into a shared
//! `Mutex`-protected vector that tests read back via [`Self::sent`].
//! Threading is exercised by seeding the dispatch's
//! `correlation_id -> message_id` map via
//! [`Self::set_thread_root`].

use super::email_dispatch::{
    EmailDispatchError, EmailSendDispatch, EmailSendReceipt, OutboundEmailMessage,
};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Mutex;

/// Records every send_email call for inspection by tests.
///
/// Tests pre-seed prior Message-IDs via [`Self::set_thread_root`] when
/// they want to exercise the threading path; otherwise the dispatch
/// reports `Ok(None)` from `lookup_thread_root` and the sink sends a
/// thread-root email.  Each `send_email` call assigns a deterministic
/// Message-ID (`test-email-msg-N`) and (when a `correlation_id` is set)
/// records it in the thread-root map so a follow-up notification with
/// the same correlation_id reuses it.
#[derive(Default)]
pub struct TestEmailDispatch {
    sent: Mutex<Vec<OutboundEmailMessage>>,
    counter: Mutex<u64>,
    /// `(tenant_id, correlation_id) -> message_id`.
    thread_roots: Mutex<HashMap<(String, String), String>>,
    /// When set, `send_email` returns this error.
    forced_send_error: Mutex<Option<EmailDispatchError>>,
    /// When set, `lookup_thread_root` returns this error.
    forced_lookup_error: Mutex<Option<String>>,
    /// Optional override for `is_available()`.
    available: Mutex<bool>,
}

impl TestEmailDispatch {
    pub fn new() -> Self {
        Self {
            sent: Mutex::new(Vec::new()),
            counter: Mutex::new(0),
            thread_roots: Mutex::new(HashMap::new()),
            forced_send_error: Mutex::new(None),
            forced_lookup_error: Mutex::new(None),
            available: Mutex::new(true),
        }
    }

    /// Snapshot of every `send_email` call so far.
    pub fn sent(&self) -> Vec<OutboundEmailMessage> {
        self.sent.lock().expect("sent lock").clone()
    }

    /// Pre-seed the prior Message-ID for `(tenant_id, correlation_id)`.
    /// `send_email` later overwrites this entry with the freshly
    /// assigned id so a subsequent send sees the latest leaf.
    pub fn set_thread_root(&self, tenant_id: &str, correlation_id: &str, message_id: &str) {
        self.thread_roots.lock().expect("thread_roots lock").insert(
            (tenant_id.to_string(), correlation_id.to_string()),
            message_id.to_string(),
        );
    }

    /// Force `send_email` to return the given error on subsequent
    /// calls.  Useful for testing the failover-to-next-sink path.
    pub fn force_send_error(&self, err: EmailDispatchError) {
        *self.forced_send_error.lock().expect("forced lock") = Some(err);
    }

    /// Force `lookup_thread_root` to return an `Unavailable` error.
    pub fn force_lookup_error(&self, message: &str) {
        *self.forced_lookup_error.lock().expect("forced lock") = Some(message.to_string());
    }

    /// Force the `is_available()` reading.  Defaults to `true`.
    pub fn set_available(&self, value: bool) {
        *self.available.lock().expect("available lock") = value;
    }
}

#[async_trait]
impl EmailSendDispatch for TestEmailDispatch {
    async fn send_email(
        &self,
        message: OutboundEmailMessage,
    ) -> Result<EmailSendReceipt, EmailDispatchError> {
        if let Some(err_proto) = self.forced_send_error.lock().expect("forced lock").take() {
            return Err(err_proto);
        }
        let mut counter = self.counter.lock().expect("counter lock");
        *counter += 1;
        let message_id = format!("test-email-msg-{}@ah.test", *counter);
        // Record the prior Message-ID in the thread-root map so a
        // follow-up notification with the same correlation_id sees the
        // latest leaf.  We use the request's tenant + correlation id;
        // missing correlation_id ⇒ no thread root recorded.
        if let Some(corr) = message.correlation_id.as_deref() {
            self.thread_roots.lock().expect("thread_roots lock").insert(
                (message.tenant_id.clone(), corr.to_string()),
                message_id.clone(),
            );
        }
        self.sent.lock().expect("sent lock").push(message);
        Ok(EmailSendReceipt { message_id })
    }

    async fn lookup_thread_root(
        &self,
        tenant_id: &str,
        correlation_id: &str,
    ) -> Result<Option<String>, EmailDispatchError> {
        if let Some(err) = self.forced_lookup_error.lock().expect("forced lock").clone() {
            return Err(EmailDispatchError::Unavailable(err));
        }
        let g = self.thread_roots.lock().expect("thread_roots lock");
        Ok(g.get(&(tenant_id.to_string(), correlation_id.to_string())).cloned())
    }

    async fn is_available(&self) -> bool {
        *self.available.lock().expect("available lock")
    }
}
