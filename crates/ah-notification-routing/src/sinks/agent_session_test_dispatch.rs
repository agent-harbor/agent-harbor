// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test double for [`AgentSessionDispatch`], mirroring
//! [`TestChatSessionDispatch`](crate::sinks::chat_session_test_dispatch::TestChatSessionDispatch).
//!
//! Records every published event and retraction so a test can assert what
//! the sink *would* have written into an agent's context without booting a
//! session, a monitor, or a database.  The negative assertions matter more
//! here than the positive ones: the failure mode of this channel is silent
//! over-delivery, so "nothing was published" has to be as easy to assert
//! as "this was published".

use super::agent_session_dispatch::{AgentSessionDispatch, AttachedMonitor};
use crate::agent_event::{EventId, NewEvent};
use crate::sinks::chat_session_dispatch::DispatchError;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Mutex;

/// Records all publish + retract calls for inspection by tests.
#[derive(Default)]
pub struct TestAgentSessionDispatch {
    /// `(org_id, recipient_id) -> AttachedMonitor`.  A missing or `None`
    /// entry models "no monitor attached".
    monitors: Mutex<HashMap<(String, String), Option<AttachedMonitor>>>,
    published: Mutex<Vec<(AttachedMonitor, NewEvent)>>,
    retracted: Mutex<Vec<(AttachedMonitor, EventId)>>,
    /// Incremented per publish so the returned [`EventId`] is deterministic
    /// and unique, like the real queue's monotonic ids.
    counter: Mutex<EventId>,
    available: Mutex<bool>,
    /// When set, `attached_monitor` returns this transport-level error
    /// instead of performing the map lookup.
    forced_monitor_error: Mutex<Option<String>>,
    /// When set, `publish_event` fails with this message — the path a test
    /// uses to prove the sink surfaces a dispatch failure rather than
    /// reporting a delivery that never happened.
    forced_publish_error: Mutex<Option<String>>,
}

impl TestAgentSessionDispatch {
    pub fn new() -> Self {
        Self {
            monitors: Mutex::new(HashMap::new()),
            published: Mutex::new(Vec::new()),
            retracted: Mutex::new(Vec::new()),
            counter: Mutex::new(0),
            available: Mutex::new(true),
            forced_monitor_error: Mutex::new(None),
            forced_publish_error: Mutex::new(None),
        }
    }

    /// Pre-seed an attached monitor for `(org_id, recipient_id)`.  Pass
    /// `None` to model "no monitor attached" explicitly.
    pub fn set_attached_monitor(
        &self,
        org_id: &str,
        recipient_id: &str,
        monitor: Option<AttachedMonitor>,
    ) {
        self.monitors
            .lock()
            .expect("monitors lock")
            .insert((org_id.to_string(), recipient_id.to_string()), monitor);
    }

    /// Snapshot the events recorded so far.
    pub fn published(&self) -> Vec<(AttachedMonitor, NewEvent)> {
        self.published.lock().expect("published lock").clone()
    }

    /// Snapshot the retractions recorded so far.
    pub fn retracted(&self) -> Vec<(AttachedMonitor, EventId)> {
        self.retracted.lock().expect("retracted lock").clone()
    }

    /// Force the `is_available()` reading.  Defaults to `true`.
    pub fn set_available(&self, value: bool) {
        *self.available.lock().expect("available lock") = value;
    }

    /// Force `attached_monitor()` to fail at the transport level.
    pub fn force_monitor_error(&self, message: &str) {
        *self.forced_monitor_error.lock().expect("forced lock") = Some(message.to_string());
    }

    /// Force `publish_event()` to fail.
    pub fn force_publish_error(&self, message: &str) {
        *self.forced_publish_error.lock().expect("forced lock") = Some(message.to_string());
    }
}

#[async_trait]
impl AgentSessionDispatch for TestAgentSessionDispatch {
    async fn attached_monitor(
        &self,
        org_id: &str,
        recipient_id: &str,
    ) -> Result<Option<AttachedMonitor>, DispatchError> {
        if let Some(message) = self.forced_monitor_error.lock().expect("forced lock").clone() {
            return Err(DispatchError::Unavailable(message));
        }
        let monitors = self.monitors.lock().expect("monitors lock");
        Ok(monitors.get(&(org_id.to_string(), recipient_id.to_string())).cloned().flatten())
    }

    async fn publish_event(
        &self,
        monitor: &AttachedMonitor,
        event: NewEvent,
    ) -> Result<EventId, DispatchError> {
        if let Some(message) = self.forced_publish_error.lock().expect("forced lock").clone() {
            return Err(DispatchError::Internal(message));
        }
        let mut counter = self.counter.lock().expect("counter lock");
        *counter += 1;
        self.published.lock().expect("published lock").push((monitor.clone(), event));
        Ok(*counter)
    }

    async fn retract_event(
        &self,
        monitor: &AttachedMonitor,
        id: EventId,
    ) -> Result<(), DispatchError> {
        self.retracted.lock().expect("retracted lock").push((monitor.clone(), id));
        Ok(())
    }

    async fn is_available(&self) -> bool {
        *self.available.lock().expect("available lock")
    }
}
