// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `watch_events` (§3.10).
//!
//! Unlike every other op, the response side of `watch_events` is a
//! stream of newline-delimited JSON [`Event`] objects on `stdout`
//! until the adapter is signalled or stdin closes. The adapter writes
//! a final `Event { kind: StreamEnd, .. }` before exiting cleanly.

use crate::auth::Auth;
use crate::PROTOCOL_VERSION;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WatchEventsRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vm_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_group_id: Option<String>,
    /// ISO-8601 resume cursor; adapter replays from this point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub ts: String,
    pub vm_id: String,
    pub kind: EventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub details: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    SpotInterruption,
    ScheduledMaintenance,
    CapacityThrottle,
    IpChanged,
    StateChanged,
    SnapshotDisrupted,
    BillingAlert,
    Generic,
    StreamEnd,
}

fn default_protocol_version() -> u32 {
    PROTOCOL_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn watch_events_request_roundtrip() {
        let r = WatchEventsRequest {
            protocol_version: PROTOCOL_VERSION,
            request_id: Some("watch-1".into()),
            auth: None,
            vm_ids: vec!["vm-1".into(), "vm-2".into()],
            session_group_id: None,
            since: Some("2026-06-10T00:00:00Z".into()),
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: WatchEventsRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn event_kinds_roundtrip() {
        let kinds = [
            EventKind::SpotInterruption,
            EventKind::ScheduledMaintenance,
            EventKind::CapacityThrottle,
            EventKind::IpChanged,
            EventKind::StateChanged,
            EventKind::SnapshotDisrupted,
            EventKind::BillingAlert,
            EventKind::Generic,
            EventKind::StreamEnd,
        ];
        for k in kinds {
            let s = serde_json::to_string(&k).unwrap();
            let back: EventKind = serde_json::from_str(&s).unwrap();
            assert_eq!(k, back);
        }
    }

    #[test]
    fn spot_interruption_event_roundtrip() {
        let mut details = BTreeMap::new();
        details.insert(
            "instance_action".into(),
            json!("terminate"),
        );
        let e = Event {
            ts: "2026-06-10T00:01:00Z".into(),
            vm_id: "vm-1".into(),
            kind: EventKind::SpotInterruption,
            warning_seconds: Some(30),
            details,
        };
        let s = serde_json::to_string(&e).unwrap();
        let back: Event = serde_json::from_str(&s).unwrap();
        assert_eq!(e, back);
    }

    #[test]
    fn stream_end_event_marker_roundtrips() {
        let e = Event {
            ts: "2026-06-10T00:02:00Z".into(),
            vm_id: "".into(),
            kind: EventKind::StreamEnd,
            warning_seconds: None,
            details: BTreeMap::new(),
        };
        let s = serde_json::to_string(&e).unwrap();
        let back: Event = serde_json::from_str(&s).unwrap();
        assert_eq!(e, back);
    }
}
