// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp Business 24-hour session-window tracker.
//!
//! Compliance requirement: outside a 24-hour window since the user's
//! last inbound message, the bot may NOT send free-form messages —
//! only pre-approved template messages (rendered with parameter
//! substitution).
//!
//! M1 ships this in-memory tracker as the canonical state.  It maps an
//! E.164 phone number to the unix-seconds timestamp of the most recent
//! inbound from that number.  Every inbound dispatch should call
//! [`SessionWindowTracker::record_inbound`]; every outbound dispatch
//! should call [`SessionWindowTracker::is_in_session`] BEFORE sending a
//! free-form text message — if the answer is `false` the caller must
//! fall back to a template message.  The M1 dispatcher wires the
//! tracking; M2 enforces the fall-back in the production outbound
//! path.
//!
//! Tests inject the `now` parameter so the gating is deterministic
//! against a stubbed clock.  Production callers pass
//! `chrono::Utc::now().timestamp()`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The compliance window in seconds — 24 hours by default.
pub const DEFAULT_SESSION_WINDOW_SECS: i64 = 24 * 3_600;

/// In-memory per-recipient last-inbound-timestamp store.
///
/// Cheap to clone (`Arc<Mutex<...>>`); intended to be threaded through
/// the [`crate::AppState`]-equivalent in `ah-rest-server` so the
/// webhook handler and the outbound dispatcher share one tracker.
#[derive(Debug, Clone)]
pub struct SessionWindowTracker {
    inner: Arc<Mutex<HashMap<String, i64>>>,
    window_secs: i64,
}

impl Default for SessionWindowTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionWindowTracker {
    /// Build a tracker with the default 24-hour window.
    pub fn new() -> Self {
        Self::with_window_secs(DEFAULT_SESSION_WINDOW_SECS)
    }

    /// Build a tracker with a custom window — used by tests that want
    /// to drive the gating with deterministic small numbers.
    pub fn with_window_secs(window_secs: i64) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            window_secs,
        }
    }

    /// Record an inbound timestamp.  Subsequent inbound calls overwrite
    /// the previous value with the more recent one — the tracker is
    /// monotonic only by convention (the M1 dispatcher passes the
    /// `messages[].timestamp` Meta sent, which is monotonic per
    /// sender).
    pub fn record_inbound(&self, phone: &str, ts: i64) {
        if phone.is_empty() {
            return;
        }
        let mut guard = self.inner.lock().expect("session-window tracker lock");
        let entry = guard.entry(phone.to_string()).or_insert(ts);
        if ts > *entry {
            *entry = ts;
        }
    }

    /// Return `true` when `now` is within the configured window after
    /// the most recent inbound from `phone`, `false` when the window
    /// has expired (or the sender has never been seen).
    ///
    /// The comparison is strict-less-than on the upper bound to match
    /// the spec's "outside a 24-hour window" wording:
    /// `now < last_inbound + window_secs`.
    pub fn is_in_session(&self, phone: &str, now: i64) -> bool {
        let guard = self.inner.lock().expect("session-window tracker lock");
        let Some(last) = guard.get(phone).copied() else {
            return false;
        };
        now < last.saturating_add(self.window_secs)
    }

    /// Test introspection: the configured window in seconds.
    pub fn window_secs(&self) -> i64 {
        self.window_secs
    }

    /// Test introspection: most recent inbound timestamp for `phone`,
    /// or `None` when the sender has never been seen.
    pub fn last_inbound(&self, phone: &str) -> Option<i64> {
        let guard = self.inner.lock().expect("session-window tracker lock");
        guard.get(phone).copied()
    }
}
