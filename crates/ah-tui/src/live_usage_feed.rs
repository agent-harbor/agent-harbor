// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's live usage feed (`specs/LLM-Request-Capture.md`
//! LRC-AREQ1): the one place every usage record of a recorded session goes
//! through before it reaches the live view, the recording and the daemon.
//!
//! Records come from three feeds:
//!
//! - the device's own capture (local MITM): one per call the capture reports
//!   on the notification socket;
//! - the remote proxy, through the hub's session event stream
//!   ([`RemoteUsageSource`]), in remote-proxy mode;
//! - the agent's transcript (Claude Code's `message.usage`), the fallback.
//!
//! [`LiveUsageFeed`] counts each provider request once
//! ([`ah_llm_usage::UsageLedger`]) and passes on only what
//! changed what it counts, so a record the hub replays, a retried request or
//! a request two feeds saw reaches the session's consumers once. A
//! transcript record is held for [`TRANSCRIPT_GRACE`] first: when a proxy's
//! record of the same request arrives in that time the transcript's is
//! dropped, so a session served by a working proxy feed never carries
//! transcript figures, and one whose proxy feed is missing (no capture, the
//! hub not forwarding) gets the transcript's records, marked partial by
//! their source.

use std::time::{Duration, Instant};

use ah_llm_usage::{Ingested, UsageLedger, usage_record};
use ah_rest_api_contract::{SessionEvent, SessionLlmUsageEvent};
use futures::stream::BoxStream;

/// How long a transcript record waits for a proxy's record of the same
/// request. Claude Code writes an entry while its response streams; the
/// capture reports the call when the response completes, and the hub
/// forwards the remote proxy's record within a round trip of that.
pub const TRANSCRIPT_GRACE: Duration = Duration::from_secs(10);

/// The hub's feed of the remote proxy's usage records for one session
/// (remote-proxy mode). Implemented by the launcher, which holds the hub's
/// address and credentials (`ah_cli`); the recorder only reads it.
pub trait RemoteUsageSource: Send + Sync {
    /// The records of `session_id` as the hub's session event stream carries
    /// them, reconnecting as needed, until the stream is dropped. Records it
    /// repeats after a reconnect are counted once by the feed.
    fn records(&self, session_id: String) -> BoxStream<'static, SessionLlmUsageEvent>;

    /// Where the viewer asks the hub for `session_id`'s context breakdown
    /// (`specs/LLM-Request-Capture.md` LRC-AREQ4: the remote proxy holds the
    /// plaintext, and the hub forwards the ask to it): `GET
    /// /api/v1/sessions/{id}/context-breakdown` with the same hub address and
    /// credential this feed reads with. `None` when this source cannot ask
    /// (the viewer then draws no breakdown beyond the usage rows).
    fn context_source(
        &self,
        _session_id: String,
    ) -> Option<std::sync::Arc<dyn crate::view_model::context_endpoint::ContextBreakdownSource>>
    {
        None
    }

    /// Where the viewer reads `session_id`'s account from (`specs/Session-
    /// Viewer-Status-Bar.md` SVSB-AREQ7): `GET /api/v1/account-limits`, whose
    /// accounts carry the fleet's runway (AL-AREQ13), and `GET
    /// /api/v1/account-picker?sessionId=…` for the alternates, with the same
    /// hub address and credential this feed reads with. `None` when this
    /// source cannot ask (the viewer then shows no runway and offers no
    /// account popup).
    fn account_source(
        &self,
        _session_id: String,
    ) -> Option<std::sync::Arc<dyn crate::view_model::account_popup::AccountSource>> {
        None
    }
}

/// A [`RemoteUsageSource`] the launcher hands the recorder
/// (`RecordArgs::remote_usage`).
#[derive(Clone)]
pub struct RemoteUsageFeed(pub std::sync::Arc<dyn RemoteUsageSource>);

impl std::fmt::Debug for RemoteUsageFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RemoteUsageFeed")
    }
}

/// See the module documentation.
#[derive(Debug, Default)]
pub struct LiveUsageFeed {
    ledger: UsageLedger,
    /// Transcript records waiting for [`TRANSCRIPT_GRACE`], by arrival.
    pending: Vec<(Instant, SessionLlmUsageEvent)>,
}

impl LiveUsageFeed {
    /// An empty feed.
    pub fn new() -> Self {
        Self::default()
    }

    /// What the feed counts.
    pub fn ledger(&self) -> &UsageLedger {
        &self.ledger
    }

    /// Offer a proxy's record (the local capture's or the remote proxy's):
    /// the event to pass on when it changed what is counted, `None` for a
    /// record of a request already counted at least as well.
    pub fn offer_proxy(&mut self, record: SessionLlmUsageEvent) -> Option<SessionEvent> {
        let request_id = record.request_id_str().into_owned();
        if !request_id.is_empty() {
            // The transcript's record of it is no longer needed.
            self.pending
                .retain(|(_, pending)| pending.request_id_str().as_ref() != request_id.as_str());
        }
        self.admit(record)
    }

    /// Offer a transcript record at `now`: held for [`TRANSCRIPT_GRACE`]
    /// ([`Self::due`]); dropped when its request is already counted or
    /// already waiting.
    pub fn offer_transcript(&mut self, record: SessionLlmUsageEvent, now: Instant) {
        let request_id = record.request_id_str().into_owned();
        if request_id.is_empty()
            || self.ledger.contains(&request_id)
            || self
                .pending
                .iter()
                .any(|(_, pending)| pending.request_id_str().as_ref() == request_id.as_str())
        {
            return;
        }
        self.pending.push((now, record));
    }

    /// The transcript records whose grace ended by `now` and whose request no
    /// proxy reported: counted now, to pass on.
    pub fn due(&mut self, now: Instant) -> Vec<SessionEvent> {
        let (due, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|(at, _)| now.saturating_duration_since(*at) >= TRANSCRIPT_GRACE);
        self.pending = waiting;
        due.into_iter().filter_map(|(_, record)| self.admit(record)).collect()
    }

    /// Every waiting transcript record, counted now (the session ended: no
    /// proxy record of them can arrive any more).
    pub fn flush(&mut self) -> Vec<SessionEvent> {
        std::mem::take(&mut self.pending)
            .into_iter()
            .filter_map(|(_, record)| self.admit(record))
            .collect()
    }

    /// Whether transcript records are waiting.
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    fn admit(&mut self, record: SessionLlmUsageEvent) -> Option<SessionEvent> {
        match self.ledger.ingest(usage_record(&record)) {
            // A gap marker is passed on too: the live view and the recording
            // must know records were lost (their figures are partial).
            Ingested::New | Ingested::Superseded | Ingested::Gap => {
                Some(SessionEvent::LlmUsage(record))
            }
            Ingested::Duplicate => None,
        }
    }
}

#[cfg(test)]
mod tests {
    //! The feed alone: no mocks, its own types.

    use super::*;
    use ah_llm_usage::{RequestRole, UsageSource};

    fn record(id: &str, source: UsageSource) -> SessionLlmUsageEvent {
        SessionLlmUsageEvent {
            request_id: id.as_bytes().to_vec(),
            role: RequestRole::Main.as_str().as_bytes().to_vec(),
            source: source.as_str().as_bytes().to_vec(),
            ..Default::default()
        }
    }

    fn ids(events: &[SessionEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::LlmUsage(record) => Some(record.request_id_str().into_owned()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn proxy_records_pass_once_and_a_replay_is_dropped() {
        let mut feed = LiveUsageFeed::new();
        assert!(feed.offer_proxy(record("r1", UsageSource::RemoteProxy)).is_some());
        // The hub replays its backlog after a reconnect.
        assert!(feed.offer_proxy(record("r1", UsageSource::RemoteProxy)).is_none());
        assert_eq!(feed.ledger().len(), 1);
    }

    #[test]
    fn a_transcript_record_waits_and_yields_to_the_proxys() {
        let mut feed = LiveUsageFeed::new();
        let start = Instant::now();
        feed.offer_transcript(record("r1", UsageSource::Transcript), start);
        // Every content block repeats it.
        feed.offer_transcript(record("r1", UsageSource::Transcript), start);
        assert!(feed.due(start + Duration::from_secs(1)).is_empty());
        // The proxy's record arrives within the grace: the transcript's is
        // dropped and the figures are not partial.
        assert!(feed.offer_proxy(record("r1", UsageSource::LocalProxy)).is_some());
        assert!(feed.due(start + TRANSCRIPT_GRACE * 2).is_empty());
        assert!(!feed.ledger().figures_partial());
        // A transcript record of a counted request is dropped at once.
        feed.offer_transcript(record("r1", UsageSource::Transcript), start);
        assert!(!feed.has_pending());
    }

    #[test]
    fn without_a_proxy_record_the_transcripts_counts_after_the_grace_marked_partial() {
        let mut feed = LiveUsageFeed::new();
        let start = Instant::now();
        feed.offer_transcript(record("r1", UsageSource::Transcript), start);
        feed.offer_transcript(
            record("r2", UsageSource::Transcript),
            start + Duration::from_secs(5),
        );
        assert_eq!(ids(&feed.due(start + TRANSCRIPT_GRACE)), vec!["r1"]);
        assert!(feed.ledger().figures_partial());
        // The session ends: what still waits is counted.
        assert_eq!(ids(&feed.flush()), vec!["r2"]);
        // A proxy record arriving late supersedes the transcript's (passed on
        // once more; the ledger still counts the request once).
        assert!(feed.offer_proxy(record("r1", UsageSource::RemoteProxy)).is_some());
        assert_eq!(feed.ledger().len(), 2);
    }
}
