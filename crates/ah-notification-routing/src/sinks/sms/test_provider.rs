// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test double for [`SmsProvider`].
//!
//! Records every `send_sms` call into a shared `Mutex`-protected vector
//! that tests read back via [`TestSmsProvider::calls`].  Tests that
//! want to exercise the failover-to-next-sink path can pin a forced
//! error via [`TestSmsProvider::force_error`].

use super::{SmsProvider, SmsProviderError, SmsReceipt};
use async_trait::async_trait;
use chrono::Utc;
use std::sync::Mutex;

/// Records every `send_sms` call for inspection by tests.
pub struct TestSmsProvider {
    id: String,
    calls: Mutex<Vec<(String, String)>>,
    counter: Mutex<u64>,
    forced_error: Mutex<Option<SmsProviderError>>,
    available: Mutex<bool>,
}

impl TestSmsProvider {
    /// Build a fresh provider keyed by `id` (returned from
    /// [`SmsProvider::id`] — useful when a test wants to assert
    /// provider_id cross-check warnings).
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            calls: Mutex::new(Vec::new()),
            counter: Mutex::new(0),
            forced_error: Mutex::new(None),
            available: Mutex::new(true),
        }
    }

    /// Snapshot of every (to, body) pair recorded so far.
    pub fn calls(&self) -> Vec<(String, String)> {
        self.calls.lock().expect("calls lock").clone()
    }

    /// Force `send_sms` to return the given error on the next call (one-shot).
    pub fn force_error(&self, err: SmsProviderError) {
        *self.forced_error.lock().expect("forced lock") = Some(err);
    }

    /// Override the `is_available()` reading.  Defaults to `true`.
    pub fn set_available(&self, value: bool) {
        *self.available.lock().expect("available lock") = value;
    }
}

#[async_trait]
impl SmsProvider for TestSmsProvider {
    fn id(&self) -> &str {
        &self.id
    }

    async fn send_sms(&self, to: &str, body: &str) -> Result<SmsReceipt, SmsProviderError> {
        if let Some(err) = self.forced_error.lock().expect("forced lock").take() {
            return Err(err);
        }
        let mut counter = self.counter.lock().expect("counter lock");
        *counter += 1;
        let provider_message_id = format!("test-sms-msg-{}", *counter);
        self.calls.lock().expect("calls lock").push((to.to_string(), body.to_string()));
        Ok(SmsReceipt {
            provider_message_id,
            sent_at: Utc::now(),
        })
    }

    async fn is_available(&self) -> bool {
        *self.available.lock().expect("available lock")
    }
}
