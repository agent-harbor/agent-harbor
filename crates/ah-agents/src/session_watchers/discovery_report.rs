// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a recording's native-session discovery reports of its watch
//! (`specs/AHR-Event-Fusion.md` § "Discovery watch reports"): each time it
//! falls back to its timer because it cannot watch, and each time it returns
//! to watching. The recorder writes them to its AHR, where they can be read
//! on a deployed recorder: one started by a recorded agent inherits that
//! child's `RUST_LOG=error`, which drops the warning.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;

/// The name of the AHR observation that records one [`DiscoveryWatchReport`].
/// It is written to the recording only.
pub const NATIVE_DISCOVERY_WATCH_EVENT: &str = "session.native.discovery-watch";

/// What starts discovery's passes from now on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiscoveryWatchBy {
    /// A timer: nothing can watch the native session roots for now.
    Timer,
    /// The recording's own file-system watcher.
    OwnWatch,
    /// The daemon's native-watch hub.
    Daemon,
}

/// One fallback to the timer, or one return from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryWatchReport {
    pub by: DiscoveryWatchBy,
    /// Why the watch failed; on a return, why it last had.
    pub reason: String,
    /// The attempts to watch again that failed since the fallback.
    pub failed_attempts: u32,
    /// How long discovery ran on its timer; `None` on a fallback.
    pub on_timer: Option<Duration>,
}

impl DiscoveryWatchReport {
    /// The observation's payload, as JSON.
    #[must_use]
    pub fn payload(&self) -> String {
        serde_json::json!({
            "watching": self.by != DiscoveryWatchBy::Timer,
            "by": self.by,
            "reason": self.reason,
            "failed_attempts": self.failed_attempts,
            "timer_ms": self
                .on_timer
                .map(|time| u64::try_from(time.as_millis()).unwrap_or(u64::MAX)),
        })
        .to_string()
    }
}

/// The reports the recorder has not written yet, shared between discovery,
/// which appends them, and the recorder, which drains them into its AHR
/// (`NativeSessionWatchPlan::discovery_watch_log`).
#[derive(Debug, Clone, Default)]
pub struct DiscoveryWatchLog(Arc<Mutex<Vec<DiscoveryWatchReport>>>);

impl DiscoveryWatchLog {
    pub(crate) fn push(&self, report: DiscoveryWatchReport) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(report);
    }

    /// The reports made since the last call, oldest first.
    #[must_use]
    pub fn drain(&self) -> Vec<DiscoveryWatchReport> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}
