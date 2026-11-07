// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device relay reporting the session's LLM traffic sources to its
//! recorder (`specs/LLM-Traffic-Sources.md` § "Proxy capture records" and
//! § "Relay tunnel records").
//!
//! In remote mode the device sees only the agent's TLS tunnels, so the
//! session's own events hold no LLM requests. What it does have:
//!
//! - the remote proxy's log of the capture session's requests, which the
//!   relay reads on its own trust and credential
//!   ([`super::relay::CaptureRecordsReader`]);
//! - its own tunnel records ([`super::relay_log::TunnelLog::drain_reported`]).
//!
//! [`TrafficReporter`] sends both to the recorder over the notification
//! socket, as [`ExpectedEventRequest::TrafficSourceRecords`] notifications:
//! first the sources declaration, then every
//! [`REPORT_INTERVAL`] whatever is new, and after the agent exits one final
//! batch of each kind (empty when nothing is new) so a reader can tell a
//! source that held nothing from one that never reported. A read that fails
//! is reported as the proxy source's status; the next successful read
//! supersedes it. The recorder writes each notification as a session event
//! of the same kind, so the records go wherever the session's events go.
//!
//! Every send is best effort: no recorder, a full channel or an unreachable
//! proxy never affects the agent's traffic.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ah_rest_api_contract::llm_traffic_sources::{
    CAPTURE_REMOTE_RELAY, ProxyCaptureSource, ProxyRequestsBatch, RelayTunnelsBatch,
    RelayTunnelsSource, SOURCE_PROXY_CAPTURE, SOURCES_SCHEMA, SessionEventsSource, SourceStatus,
    SourcesDeclaration, TrafficSourceEvent,
};
use tokio::sync::broadcast;
use tokio_util::task::TaskTracker;

use super::relay::{CaptureRecordsReader, RecordsReadError};
use super::relay_log::TunnelLog;
use crate::notification_socket::{
    ExpectedEventRequest, NotificationSocketServer, TrafficSourceRecordsData,
    send_traffic_source_records,
};

/// How often the relay reads the proxy's log and its own tunnel records
/// while the agent runs.
pub const REPORT_INTERVAL: Duration = Duration::from_secs(15);

/// How long the relay keeps trying to reach the recorder's notification sink
/// (a sandboxed relay cannot bind where the recorder connects).
const SINK_CONNECT_BUDGET: Duration = Duration::from_secs(5);

/// How long the relay waits, after its last report, for the recorder to take
/// what is queued.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// The most pages one report reads from the proxy, so a backlog is caught up
/// over several reports rather than holding one open indefinitely.
const MAX_PAGES_PER_REPORT: usize = 20;

/// The most records one notification carries. The recorder refuses a
/// notification over 1 MiB (`ah_core::expected_events_client`), and a record
/// is a few hundred bytes at most (every field is bounded upstream).
const MAX_RECORDS_PER_NOTIFICATION: usize = 500;

/// How long the relay waits for the recorder to connect before declaring the
/// sources, as the capture wrapper waits before its first notification: a
/// broadcast with no subscriber is dropped.
const SUBSCRIBER_WAIT: Duration = Duration::from_secs(5);

/// `records` in notifications of at most [`MAX_RECORDS_PER_NOTIFICATION`],
/// each with whether it is the last; one empty chunk for no records, so a
/// final report still sends its marker.
fn chunks<T>(mut records: Vec<T>) -> Vec<(Vec<T>, bool)> {
    let mut out = Vec::new();
    while records.len() > MAX_RECORDS_PER_NOTIFICATION {
        let rest = records.split_off(MAX_RECORDS_PER_NOTIFICATION);
        out.push((std::mem::replace(&mut records, rest), false));
    }
    out.push((records, true));
    out
}

/// The notification socket the relay reports on, and its server task.
pub struct ReportSocket {
    tx: broadcast::Sender<ExpectedEventRequest>,
    shutdown: Arc<AtomicBool>,
    clients: TaskTracker,
    server: tokio::task::JoinHandle<()>,
}

impl ReportSocket {
    /// Bind the notification socket at `socket` (where the recorder connects)
    /// and, when the recorder offers one, also deliver to its `sink`.
    pub async fn start(socket: &Path, sink: Option<&Path>) -> std::io::Result<Self> {
        let server = NotificationSocketServer::bind(socket).await?;
        if let Some(sink) = sink {
            // Fail open, as the capture wrapper does: without the sink the
            // recorder gets nothing, and the agent's traffic is unaffected.
            if let Err(error) = server.attach_outbound(sink, SINK_CONNECT_BUDGET).await {
                tracing::warn!(
                    sink = %sink.display(),
                    %error,
                    "device relay: cannot reach the recorder's notification sink; its traffic \
                     records will not reach the recorder"
                );
            }
        }
        let tx = server.event_sender();
        let shutdown = server.shutdown_flag();
        let clients = server.client_tracker();
        let server = tokio::spawn(async move {
            if let Err(error) = server.run().await {
                tracing::warn!(%error, "device relay: notification socket server ended");
            }
        });
        Ok(Self {
            tx,
            shutdown,
            clients,
            server,
        })
    }

    /// The channel notifications are sent on.
    pub fn sender(&self) -> broadcast::Sender<ExpectedEventRequest> {
        self.tx.clone()
    }

    /// Let connected recorders take what is queued, then stop.
    pub async fn finish(self) {
        self.shutdown.store(true, Ordering::Relaxed);
        self.clients.close();
        if tokio::time::timeout(DRAIN_TIMEOUT, self.clients.wait()).await.is_err() {
            tracing::warn!("device relay: notification drain timed out; records may be lost");
        }
        self.server.abort();
        let _ = self.server.await;
    }
}

/// What the relay reports, and its cursor in the proxy's log.
pub struct TrafficReporter {
    tx: broadcast::Sender<ExpectedEventRequest>,
    /// `None` for a guest relay, which reads no proxy log.
    reader: Option<CaptureRecordsReader>,
    /// Whether the proxy's log is a source (a reader was given); kept apart
    /// from `reader`, which a report takes while it reads.
    reads_proxy_log: bool,
    tunnel_log: Arc<TunnelLog>,
    /// The capture session (the launch) the records belong to.
    capture_session_id: String,
    /// The remote proxy's origin, for the declaration.
    origin: String,
    /// The last proxy record read.
    after: u64,
    /// The last read failed (a status was sent and stands).
    failing: bool,
}

impl TrafficReporter {
    /// A reporter sending on `tx`.
    pub fn new(
        tx: broadcast::Sender<ExpectedEventRequest>,
        reader: Option<CaptureRecordsReader>,
        tunnel_log: Arc<TunnelLog>,
        capture_session_id: String,
        origin: String,
    ) -> Self {
        Self {
            tx,
            reads_proxy_log: reader.is_some(),
            reader,
            tunnel_log,
            capture_session_id,
            origin,
            after: 0,
            failing: false,
        }
    }

    fn send(&self, event: &TrafficSourceEvent) {
        let data = TrafficSourceRecordsData {
            session_id: Vec::new(),
            kind: event.kind().as_bytes().to_vec(),
            payload: event.payload_json(),
            sent_at_ns: chrono::Utc::now()
                .timestamp_nanos_opt()
                .and_then(|ns| u64::try_from(ns).ok())
                .unwrap_or(0),
        };
        if let Err(error) = send_traffic_source_records(&self.tx, data) {
            tracing::debug!(%error, kind = event.kind(), "device relay: a traffic record was not sent");
        }
    }

    /// Declare the session's sources: a remote-relay launch whose requests
    /// the proxy logs and whose tunnels the relay logs.
    pub fn declare(&self) {
        self.send(&TrafficSourceEvent::Sources(SourcesDeclaration {
            schema: SOURCES_SCHEMA,
            recording: "on".to_string(),
            off_reason: None,
            session_events: SessionEventsSource {
                capture: CAPTURE_REMOTE_RELAY.to_string(),
                bodies: false,
            },
            proxy_capture: self.reads_proxy_log.then(|| ProxyCaptureSource {
                origin: self.origin.clone(),
                capture_session_id: self.capture_session_id.clone(),
            }),
            relay_tunnels: Some(RelayTunnelsSource { declared: true }),
        }));
    }

    /// Report what is new: the proxy's records after the cursor and the
    /// relay's tunnel records. With `is_final`, after the agent exited, each
    /// kind is sent even when empty and marked final.
    pub async fn report(&mut self, is_final: bool) {
        self.report_proxy(is_final).await;
        let records = self.tunnel_log.drain_reported();
        if is_final || !records.is_empty() {
            for (records, last) in chunks(records) {
                self.send(&TrafficSourceEvent::RelayTunnels(RelayTunnelsBatch {
                    capture_session_id: self.capture_session_id.clone(),
                    records,
                    is_final: is_final && last,
                }));
            }
        }
    }

    async fn report_proxy(&mut self, is_final: bool) {
        // Taken for the report, so the cursor can move while it reads.
        let Some(reader) = self.reader.take() else {
            return;
        };
        self.report_proxy_with(&reader, is_final).await;
        self.reader = Some(reader);
    }

    async fn report_proxy_with(&mut self, reader: &CaptureRecordsReader, is_final: bool) {
        let mut records = Vec::new();
        let mut failure: Option<RecordsReadError> = None;
        for _ in 0..MAX_PAGES_PER_REPORT {
            match reader.read_after(&self.capture_session_id, self.after).await {
                Ok(page) => {
                    let full = page.records.len() >= super::capture::MAX_REQUEST_RECORDS_PER_PAGE;
                    self.after = page.next.max(self.after);
                    records.extend(page.records);
                    if full {
                        continue;
                    }
                    // LRC-AREQ5: once every record of a session the proxy
                    // closed is read, the session that replaced it is read
                    // from its first record, declared as a source of its own.
                    let next = reader.session_after(&self.capture_session_id);
                    match next {
                        Some(next) if page.closed => {
                            self.follow(next, std::mem::take(&mut records));
                        }
                        _ => break,
                    }
                }
                // A session the proxy no longer knows has no records left to
                // read; the one that replaced it has.
                Err(RecordsReadError::Refused { status, ref code })
                    if super::relay::refusal_names_an_unusable_capture_session(status, code)
                        && reader.session_after(&self.capture_session_id).is_some() =>
                {
                    if let Some(next) = reader.session_after(&self.capture_session_id) {
                        self.follow(next, std::mem::take(&mut records));
                    }
                }
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        // Records read before a failure are still delivered.
        let read_any = !records.is_empty();
        if let Some(error) = failure {
            if read_any {
                self.send_proxy_batch(records, false);
            }
            // One status per failing streak; it stands until a batch follows.
            if !self.failing || is_final {
                tracing::info!(%error, "device relay: could not read the proxy's capture log");
                self.send(&TrafficSourceEvent::Status(SourceStatus {
                    source: SOURCE_PROXY_CAPTURE.to_string(),
                    capture_session_id: self.capture_session_id.clone(),
                    state: "unreachable".to_string(),
                    reason: error.reason().to_string(),
                    detail: Some(error.to_string()),
                }));
            }
            self.failing = true;
            return;
        }
        // A successful read after a failure is reported even when empty, so
        // it supersedes the standing status.
        if read_any || is_final || self.failing {
            self.send_proxy_batch(records, is_final);
        }
        self.failing = false;
    }

    /// Move the cursor to `next`, the session that replaced the one read
    /// so far (LRC-AREQ5): the old session's last `records` go out as its
    /// final batch, since nothing more is served under it, and `next` is
    /// declared and read from its first record.
    fn follow(
        &mut self,
        next: String,
        records: Vec<ah_rest_api_contract::llm_traffic_sources::ProxyRequestRecord>,
    ) {
        self.send_proxy_batch(records, true);
        self.capture_session_id = next;
        self.after = 0;
        self.declare();
    }

    fn send_proxy_batch(
        &self,
        records: Vec<ah_rest_api_contract::llm_traffic_sources::ProxyRequestRecord>,
        is_final: bool,
    ) {
        for (records, last) in chunks(records) {
            self.send(&TrafficSourceEvent::ProxyRequests(ProxyRequestsBatch {
                capture_session_id: self.capture_session_id.clone(),
                records,
                is_final: is_final && last,
            }));
        }
    }

    /// Report every [`REPORT_INTERVAL`] until `stop` fires, then once more,
    /// final.
    pub async fn run_until(mut self, mut stop: tokio::sync::oneshot::Receiver<()>) {
        // Give the recorder a moment to connect, so the declaration is not
        // dropped. Without one (a launch nobody records) the reports are
        // sent anyway, to no one.
        let deadline = tokio::time::Instant::now() + SUBSCRIBER_WAIT;
        while self.tx.receiver_count() == 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        self.declare();
        let mut ticks = tokio::time::interval(REPORT_INTERVAL);
        // The first tick fires at once; the declaration is enough then.
        ticks.tick().await;
        loop {
            tokio::select! {
                _ = ticks.tick() => self.report(false).await,
                _ = &mut stop => break,
            }
        }
        self.report(true).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A report never sends a notification the recorder would refuse, and a
    /// final report of nothing still sends its marker.
    #[test]
    fn records_are_sent_in_bounded_chunks_with_the_last_marked() {
        let none = chunks(Vec::<u32>::new());
        assert_eq!(none, vec![(Vec::new(), true)]);

        let records: Vec<u32> = (0..(MAX_RECORDS_PER_NOTIFICATION as u32 * 2 + 1)).collect();
        let sent = chunks(records.clone());
        assert_eq!(sent.len(), 3);
        assert!(sent.iter().all(|(chunk, _)| chunk.len() <= MAX_RECORDS_PER_NOTIFICATION));
        assert_eq!(
            sent.iter().map(|(_, last)| *last).collect::<Vec<_>>(),
            [false, false, true]
        );
        let rejoined: Vec<u32> = sent.into_iter().flat_map(|(chunk, _)| chunk).collect();
        assert_eq!(rejoined, records, "in order, none lost");
    }
}
