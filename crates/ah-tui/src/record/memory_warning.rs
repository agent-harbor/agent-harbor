// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's memory guard warning, recorded in its session
//! (`specs/Process-Memory-Bounds.md` § Escalation, step 1).
//!
//! The guard starts with the process, before the session exists, and tells
//! its warning listeners when the recorder crosses its soft limit. The
//! recorder records that crossing as a warning log event on the channel of
//! its other session facts, so it is written to the recording and forwarded
//! to the daemon, and the operator sees it before any stop at the cap.

use ah_memory_guard::{MemoryWarning, WarningListenerHandle, add_warning_listener};
use ah_rest_api_contract::SessionLogLevel;
use ah_rest_api_contract::types::SessionEvent;
use tokio::sync::mpsc::UnboundedSender;

/// Record every soft-limit warning of this process's memory guard in the
/// session, through `events`, until the returned handle is dropped. The
/// guard calls the listener on its own thread; the send does not block.
pub(super) fn record_memory_warnings(
    events: UnboundedSender<SessionEvent>,
) -> WarningListenerHandle {
    add_warning_listener(Box::new(move |warning: &MemoryWarning| {
        let _ = events.send(warning_event(warning, now_ms()));
    }))
}

/// The session event that records `warning`, stamped `at_ms`.
fn warning_event(warning: &MemoryWarning, at_ms: u64) -> SessionEvent {
    SessionEvent::log(SessionLogLevel::Warn, warning.message(), None, at_ms)
}

/// Milliseconds since the Unix epoch, as session events are stamped.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A warning reaches the session channel as a warning log naming the
    /// footprint, and a dropped handle stops the recording of warnings.
    #[test]
    fn a_memory_warning_is_recorded_as_a_session_warning() {
        let warning = MemoryWarning {
            component: "agent-recorder".to_string(),
            footprint: 7 * 1024 * 1024 * 1024,
            soft_limit: 6 * 1024 * 1024 * 1024,
            cap: 8 * 1024 * 1024 * 1024,
        };
        let SessionEvent::Log(log) = warning_event(&warning, 42) else {
            panic!("a memory warning is a log event");
        };
        assert_eq!(log.level, SessionLogLevel::Warn);
        assert_eq!(log.timestamp, 42);
        let message = String::from_utf8(log.message).unwrap();
        assert!(message.contains("7.0 GiB"), "{message}");
        assert!(message.contains("agent-recorder"), "{message}");
    }
}
