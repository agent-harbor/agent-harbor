// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where an event from the recorder's notification listener goes besides
//! the recording: the daemon and the live view, the live view only, or
//! nowhere else.

use ah_rest_api_contract::SessionEvent;

use super::sent_to_daemon;

/// Where a listener event goes besides the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ListenerEventRoute {
    /// To the daemon and the live view ([`sent_to_daemon`]).
    Deliver,
    /// To the live view only: an event the prevented-halts derivation reads
    /// (a proxy hold and its reason, an overload hold), which the recorder's
    /// own fold must see so the viewer it hosts counts it
    /// (`specs/Prevented-Halts-Metric.md` PHM-AREQ1) and its Session
    /// Analytics view folds it (`specs/Session-Viewer-Status-Bar.md`
    /// § "Open analytics in the recorder and the viewers").
    Show,
    /// Nowhere else: an `LlmTraffic` body and the like.
    RecordOnly,
}

pub(super) fn listener_event_route(event: &SessionEvent) -> ListenerEventRoute {
    if sent_to_daemon(event) {
        ListenerEventRoute::Deliver
    } else if ah_analytics::PreventedHaltsDerivation::reads(event) {
        ListenerEventRoute::Show
    } else {
        ListenerEventRoute::RecordOnly
    }
}

#[cfg(test)]
mod tests {
    use super::super::{RecorderEventSinks, SessionEventSink};
    use super::*;
    use tokio::sync::mpsc;

    /// A sink whose live view is an unbounded channel, and its receiver.
    fn sinks(session_id: &str) -> (RecorderEventSinks, mpsc::UnboundedReceiver<SessionEvent>) {
        let (tx, rx) = mpsc::unbounded_channel::<SessionEvent>();
        (
            RecorderEventSinks {
                daemon: None,
                live_view: Some(tx),
                prevented_halts: ah_analytics::SessionPreventedHalts::new(session_id.to_string()),
            },
            rx,
        )
    }

    /// A proxy hold reaches the recorder from its notification listener,
    /// which sends the daemon only the kinds it uploads. The hold and its
    /// reason still reach the live view and its fold, so the viewer counts
    /// it; nothing of it goes to the daemon. Control: a status event the
    /// derivation does not read is recorded only.
    #[test]
    fn a_listener_hold_is_shown_to_the_live_view_and_counted() {
        let pair = SessionEvent::proxy_rate_limit_absorbed_pair(
            "req-1",
            2,
            1_000,
            ah_rest_api_contract::ProxyHoldReason::Overload,
            10,
        );
        for event in &pair {
            assert_eq!(
                listener_event_route(event),
                ListenerEventRoute::Show,
                "{event:?}"
            );
        }
        assert_eq!(
            listener_event_route(&SessionEvent::status(
                ah_rest_api_contract::SessionStatus::Running,
                1
            )),
            ListenerEventRoute::RecordOnly
        );
        let (mut sinks, mut rx) = sinks("sess-record-hold");
        for event in pair {
            sinks.show(event);
        }
        let mut leaves = Vec::new();
        let mut shown = 0;
        while let Ok(event) = rx.try_recv() {
            match event {
                SessionEvent::PreventedHalts(publication) => {
                    leaves = publication
                        .leaves
                        .iter()
                        .map(|l| (String::from_utf8_lossy(&l.leaf).into_owned(), l.count))
                        .collect();
                }
                _ => shown += 1,
            }
        }
        assert_eq!(shown, 2, "the hold and its reason reach the live view");
        assert_eq!(leaves, vec![("proxy.overload".to_string(), 1)]);
    }
}
