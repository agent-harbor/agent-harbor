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
//!
//! The remote proxy numbers each capture session's records (`seq`,
//! LRC-AREQ1 "Record numbers"), and [`LiveUsageFeed::offer_remote`] reads the
//! numbers: a number past the next one expected is a hole (records lost at
//! the proxy, or held by a hub that restarted), recorded
//! ([`LiveUsageFeed::number_holes`]) and passed on as a `gap` marker before
//! the record, so the figures are partial from the first missing record on.
//! What is written further (the recording, the daemon, the live view) is
//! records and markers only; the numbers stop here.

use std::collections::HashMap;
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

    /// [`Self::records`], told of each request the recorder sees itself
    /// (`requests`; LRC-AREQ1, "Reconnecting to the hub's stream"): a hub
    /// that does not serve the session yet (or no longer) is asked again
    /// when the session makes a request, rather than on a timer. The default
    /// ignores the signal.
    fn records_on_requests(
        &self,
        session_id: String,
        requests: LocalRequests,
    ) -> BoxStream<'static, SessionLlmUsageEvent> {
        let _ = requests;
        self.records(session_id)
    }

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

/// The recorder's signal that the session made a request it saw itself: the
/// agent's transcript recorded one, or the device's own capture reported
/// one (LRC-AREQ1). [`RemoteUsageSource::records_on_requests`] waits on it
/// while the hub does not serve the session, so an idle session does not
/// ask the hub on a timer.
///
/// A request seen while nobody waits is kept (one, however many arrive), so
/// the next wait ends at once.
///
/// The recorder also says when the agent exited and it is draining the
/// feed's last records ([`Self::ending`]): from then on the feed asks the
/// hub at once rather than waiting for a request that will not come, since
/// a short session's records may otherwise still be waiting on the hub when
/// the recorder stops reading.
#[derive(Debug, Clone, Default)]
pub struct LocalRequests(std::sync::Arc<LocalRequestsInner>);

#[derive(Debug, Default)]
struct LocalRequestsInner {
    /// Each request (and the ending) wakes one wait, or is kept for the next.
    requests: tokio::sync::Notify,
    /// Wakes every wait for the ending ([`LocalRequests::ended`]).
    ended: tokio::sync::Notify,
    ending: std::sync::atomic::AtomicBool,
}

impl LocalRequests {
    /// A signal with no request seen yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The session made a request.
    pub fn seen(&self) {
        self.0.requests.notify_one();
    }

    /// Wait for the next request (or the one seen since the last wait). The
    /// ending counts as one.
    pub async fn next(&self) {
        self.0.requests.notified().await;
    }

    /// The agent exited and the recorder is reading the feed's last records:
    /// the feed should ask the hub now.
    pub fn ending(&self) {
        self.0.ending.store(true, std::sync::atomic::Ordering::SeqCst);
        self.0.ended.notify_waiters();
        self.0.requests.notify_one();
    }

    /// Whether [`Self::ending`] was called.
    pub fn is_ending(&self) -> bool {
        self.0.ending.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Wait until [`Self::ending`] is called; at once if it was.
    pub async fn ended(&self) {
        let ended = self.0.ended.notified();
        tokio::pin!(ended);
        // Registered before the flag is read, so an ending between the two
        // still wakes this wait.
        ended.as_mut().enable();
        if self.is_ending() {
            return;
        }
        ended.await;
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

/// Records of one capture session that never reached the feed: the numbers
/// `first..=last` were skipped (LRC-AREQ1, "Record numbers").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumberHole {
    /// The capture session whose numbers were skipped.
    pub capture_session_id: String,
    /// The first missing number.
    pub first: u64,
    /// The last missing number.
    pub last: u64,
}

/// What the feed knows of one capture session's numbers.
#[derive(Debug)]
struct CaptureSessionNumbers {
    /// The number expected next: one past the highest seen, from 1.
    next: u64,
    /// The request id of each number seen, to tell a re-post (same number,
    /// same request) from a reused number.
    held: HashMap<u64, Vec<u8>>,
}

impl Default for CaptureSessionNumbers {
    fn default() -> Self {
        Self {
            next: 1,
            held: HashMap::new(),
        }
    }
}

/// See the module documentation.
#[derive(Debug, Default)]
pub struct LiveUsageFeed {
    ledger: UsageLedger,
    /// Transcript records waiting for [`TRANSCRIPT_GRACE`], by arrival.
    pending: Vec<(Instant, SessionLlmUsageEvent)>,
    /// The remote proxy's numbers seen, by capture session.
    numbers: HashMap<Vec<u8>, CaptureSessionNumbers>,
    /// The holes found in them, in the order found.
    holes: Vec<NumberHole>,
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

    /// Offer a record of the remote proxy, as the hub's stream carries it:
    /// [`Self::offer_proxy`], after reading its number (LRC-AREQ1, "Record
    /// numbers"; a record without one, from a proxy or a hub that predates
    /// them, is only offered). Per capture session:
    ///
    /// - a number past the next one expected is a hole: recorded, and a `gap`
    ///   marker is passed on before the record;
    /// - a number held with the same request id is a re-post, which the
    ///   ledger drops as the request it already counts;
    /// - a number lower than the next one expected, with a request the feed
    ///   has not counted, means the proxy reused numbers (it lost its counter
    ///   in a crash): the record is kept and counted once, after a `gap`
    ///   marker, since what else was lost cannot be told.
    ///
    /// No record is dropped for its number. Returns what to pass on, in order.
    pub fn offer_remote(&mut self, mut record: SessionLlmUsageEvent) -> Vec<SessionEvent> {
        let mut passed = Vec::new();
        let loss = self.numbers_mark_a_loss(&record);
        // The numbers stop here: what is passed on is written to the
        // recording and the daemon, which read records and gap markers only.
        record.number = None;
        if loss {
            let gap = SessionLlmUsageEvent {
                source: ah_rest_api_contract::LLM_USAGE_SOURCE_GAP.as_bytes().to_vec(),
                session_id: record.session_id.clone(),
                ..Default::default()
            };
            passed.extend(self.admit(gap));
        }
        passed.extend(self.offer_proxy(record));
        passed
    }

    /// The holes found in the remote proxy's numbers, in the order found.
    pub fn number_holes(&self) -> &[NumberHole] {
        &self.holes
    }

    /// Read `record`'s number into what the feed knows: whether it shows
    /// records were lost (a hole, or a reused number).
    fn numbers_mark_a_loss(&mut self, record: &SessionLlmUsageEvent) -> bool {
        let Some(number) = record.number.as_deref() else {
            return false;
        };
        let (seq, capture_session_id) = (number.seq, &number.capture_session_id);
        let counted = self.ledger.contains(record.request_id_str().as_ref());
        let numbers = self.numbers.entry(capture_session_id.clone()).or_default();
        if numbers.held.get(&seq) == Some(&record.request_id) {
            // A re-post: the same record again.
            return false;
        }
        let loss = if seq > numbers.next {
            let hole = NumberHole {
                capture_session_id: String::from_utf8_lossy(capture_session_id).into_owned(),
                first: numbers.next,
                last: seq - 1,
            };
            tracing::warn!(
                capture_session_id = %hole.capture_session_id,
                first = hole.first,
                last = hole.last,
                "usage records of the remote proxy were lost; the figures are partial"
            );
            self.holes.push(hole);
            true
        } else if seq < numbers.next && !counted {
            tracing::warn!(
                capture_session_id = %String::from_utf8_lossy(capture_session_id),
                seq,
                next = numbers.next,
                "the remote proxy reused a record number; the figures are partial"
            );
            true
        } else {
            false
        };
        numbers.next = numbers.next.max(seq.saturating_add(1));
        numbers.held.entry(seq).or_insert_with(|| record.request_id.clone());
        loss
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
                SessionEvent::LlmUsage(record) if record.source == b"gap" => Some("<gap>".into()),
                SessionEvent::LlmUsage(record) => Some(record.request_id_str().into_owned()),
                _ => None,
            })
            .collect()
    }

    /// The ending wakes a wait for it, is kept as a request for the next
    /// wait on requests, and is remembered for every later wait for it.
    #[tokio::test]
    async fn the_ending_wakes_its_waits_and_counts_as_a_request() {
        let within = std::time::Duration::from_secs(5);
        let requests = LocalRequests::new();
        let waiter = tokio::spawn({
            let requests = requests.clone();
            async move { requests.ended().await }
        });
        // Negative control: nothing ends the wait before the ending.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), requests.ended())
                .await
                .is_err()
        );
        assert!(!requests.is_ending());
        requests.ending();
        tokio::time::timeout(within, waiter)
            .await
            .expect("the ending woke the waiting wait")
            .expect("the waiter ran");
        tokio::time::timeout(within, requests.next())
            .await
            .expect("the ending was kept as a request");
        tokio::time::timeout(within, requests.ended())
            .await
            .expect("a wait after the ending ends at once");
    }

    /// A remote proxy's record numbered `seq` in capture session `cs`.
    fn numbered(id: &str, cs: &str, seq: u64) -> SessionLlmUsageEvent {
        SessionLlmUsageEvent {
            number: Some(Box::new(ah_rest_api_contract::UsageRecordNumber {
                capture_session_id: cs.as_bytes().to_vec(),
                seq,
            })),
            ..record(id, UsageSource::RemoteProxy)
        }
    }

    /// LRC-AREQ1, "Record numbers": after 1-3, a second 3 with the same
    /// request id is a re-post, ignored, and the figures stay complete; a 2
    /// with a new request id is a reused number: kept, counted once, and the
    /// figures are partial from there. Control: 1-3 with no repeat stays
    /// complete.
    #[test]
    fn the_reader_ignores_a_reposted_seq_and_keeps_a_backward_one() {
        let mut feed = LiveUsageFeed::new();
        for (id, seq) in [("r1", 1), ("r2", 2), ("r3", 3)] {
            assert_eq!(ids(&feed.offer_remote(numbered(id, "cs", seq))), vec![id]);
        }
        assert!(!feed.ledger().figures_partial(), "control: 1-3 is complete");

        assert!(
            feed.offer_remote(numbered("r3", "cs", 3)).is_empty(),
            "a re-post"
        );
        assert!(!feed.ledger().figures_partial(), "a re-post loses nothing");
        assert_eq!(feed.ledger().len(), 3);

        assert_eq!(
            ids(&feed.offer_remote(numbered("r4", "cs", 2))),
            vec!["<gap>", "r4"],
            "a reused number is kept, after a gap marker"
        );
        assert!(feed.ledger().figures_partial());
        assert_eq!(feed.ledger().len(), 4, "counted once");
        assert!(
            feed.offer_remote(numbered("r4", "cs", 2)).is_empty(),
            "and once only"
        );
        assert!(feed.number_holes().is_empty(), "no number was skipped");
        // What is passed on carries no number.
        let passed = feed.offer_remote(numbered("r9", "cs", 9));
        assert!(passed.iter().all(|event| matches!(
            event,
            SessionEvent::LlmUsage(record) if record.number.is_none()
        )));
    }

    /// A number past the next one expected is a hole: recorded, and a gap
    /// marker comes before the record. Capture sessions are numbered apart,
    /// and a record without a number (an older proxy) is only offered.
    #[test]
    fn a_skipped_number_is_a_recorded_hole_and_a_gap_marker() {
        let mut feed = LiveUsageFeed::new();
        assert_eq!(ids(&feed.offer_remote(numbered("r1", "cs", 1))), vec!["r1"]);
        assert_eq!(
            ids(&feed.offer_remote(numbered("a1", "other", 1))),
            vec!["a1"]
        );
        assert_eq!(
            ids(&feed.offer_remote(record("old", UsageSource::RemoteProxy))),
            vec!["old"]
        );
        assert!(
            !feed.ledger().figures_partial(),
            "control: nothing lost yet"
        );

        assert_eq!(
            ids(&feed.offer_remote(numbered("r4", "cs", 4))),
            vec!["<gap>", "r4"]
        );
        assert!(feed.ledger().figures_partial());
        assert_eq!(
            feed.number_holes(),
            &[NumberHole {
                capture_session_id: "cs".into(),
                first: 2,
                last: 3,
            }]
        );
        // The next number follows on without another hole.
        assert_eq!(ids(&feed.offer_remote(numbered("r5", "cs", 5))), vec!["r5"]);
        assert_eq!(feed.number_holes().len(), 1);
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
