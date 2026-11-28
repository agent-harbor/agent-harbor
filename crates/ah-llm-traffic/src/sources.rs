// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What every source of a session's LLM traffic held
//! (`specs/LLM-Traffic-Sources.md` § "Availability").
//!
//! A session's traffic can be in its own events, in the remote proxy's
//! capture-session log, and in the device relay's tunnel log; the device
//! delivers the last two as session events
//! ([`ah_rest_api_contract::llm_traffic_sources`]). [`SourceTally`] reads a
//! session's events in one pass that parses no body and reports, per source,
//! whether it was read and what it held. The overall state is
//! [`AvailabilityState::None`] only when that is established (LTS-AREQ1): an
//! empty list is never reported as "no traffic" while a source the session
//! used could not be read, has not finished reporting, or was never declared.
//!
//! The remote sources are tracked per **launch**, which is per capture
//! session: an agent that restarts opens a new capture session and a new
//! relay, whose tunnel numbering starts again at 1. A launch's source is
//! `empty` only after its final batch (the one the wrapper sends after the
//! agent exited) arrived with nothing in it; until then it is `pending`, and
//! `unreachable` once the session ended without it.

use std::collections::{BTreeMap, HashSet};

use ah_credentials::traffic_redaction::TrafficRedactor;
use ah_rest_api_contract::SessionEvent;
use ah_rest_api_contract::llm_traffic_sources::{
    CAPTURE_LOCAL_MITM, CAPTURE_NONE, CAPTURE_REMOTE_RELAY, OFF_MONITORING_DISABLED,
    SOURCE_PROXY_CAPTURE, SOURCE_RELAY_TUNNELS, SourceStatus, SourcesDeclaration,
    TrafficSourceEvent, is_valid_capture_session_id,
};

use crate::model::{AvailabilityState, SourceKind, SourceReport, SourceState, TrafficAvailability};

/// The availability reason codes (the spec's table).
pub mod reason {
    /// Bodies are present.
    pub const CAPTURED: &str = "captured";
    /// Per-call metadata from the session's own capture, without bodies.
    pub const METADATA_ONLY: &str = "metadata_only";
    /// Only the proxy's or the relay's metadata records exist.
    pub const PROXY_METADATA_ONLY: &str = "proxy_metadata_only";
    /// Monitoring was disabled for the session.
    pub const RECORDING_OFF: &str = "recording_off";
    /// Monitoring ran, but request capture did not.
    pub const CAPTURE_OFF: &str = "capture_off";
    /// Every source in use was read and held nothing.
    pub const NO_REQUESTS: &str = "no_requests";
    /// A source could not be read.
    pub const SOURCE_UNREACHABLE: &str = "source_unreachable";
    /// The session runs and a source has not finished reporting.
    pub const SOURCE_PENDING: &str = "source_pending";
    /// A recording older than the declaration, with nothing to settle it.
    pub const SOURCES_NOT_DECLARED: &str = "sources_not_declared";
    /// A declared remote source sent no final batch before the session ended.
    pub const NOT_DELIVERED: &str = "not_delivered";
}

/// What the session's own capture was set up to record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnCapture {
    /// Monitoring was disabled.
    MonitoringOff,
    /// Monitoring ran without request capture (or the agent has no route).
    CaptureOff,
    /// A capture wrapper ran the agent on this device.
    Captured,
    /// A remote-relay launch: the device sees only tunnels, by design.
    RemoteRelay,
    /// Nothing declares it.
    Unknown,
}

/// One launch's delivery of one remote source.
#[derive(Debug, Clone, Default)]
struct Delivery {
    /// The launch declared the source, or delivered from it.
    in_use: bool,
    /// Distinct records, by `seq`.
    records: HashSet<u64>,
    /// The final batch arrived.
    finished: bool,
    /// Ordinal of the last batch.
    last_batch: Option<u64>,
    /// The last status, and its ordinal.
    status: Option<(u64, SourceStatus)>,
}

impl Delivery {
    /// The status that still stands: one no later batch superseded.
    fn standing_status(&self) -> Option<&SourceStatus> {
        let (at, status) = self.status.as_ref()?;
        self.last_batch.is_none_or(|batch| batch < *at).then_some(status)
    }

    fn batch(&mut self, ordinal: u64, seqs: impl IntoIterator<Item = u64>, is_final: bool) {
        self.in_use = true;
        self.records.extend(seqs);
        self.finished |= is_final;
        self.last_batch = Some(ordinal);
    }

    /// This launch's state, as [`SourceReport`] fields without kind and count.
    fn state(&self, session_ended: bool) -> Option<SourceReport> {
        if !self.in_use {
            return None;
        }
        let standing = self.standing_status();
        Some(if !self.records.is_empty() {
            // Records were read; a later failed read is reported beside them,
            // so a partial list is not shown as complete.
            SourceReport {
                state: SourceState::Read,
                reason: standing.map(|status| status.reason.clone()),
                detail: standing.and_then(|status| status.detail.clone()),
                ..SourceReport::default()
            }
        } else if let Some(status) = standing {
            SourceReport {
                state: SourceState::Unreachable,
                reason: Some(status.reason.clone()),
                detail: status.detail.clone(),
                ..SourceReport::default()
            }
        } else if self.finished {
            state(SourceState::Empty)
        } else if session_ended {
            SourceReport {
                detail: Some(
                    "the device sent no final report from it before the session ended".into(),
                ),
                ..with_reason(SourceState::Unreachable, reason::NOT_DELIVERED)
            }
        } else {
            state(SourceState::Pending)
        })
    }
}

/// One launch (capture session) of a remote-relay session.
#[derive(Debug, Clone, Default)]
struct Launch {
    proxy: Delivery,
    tunnels: Delivery,
}

/// A one-pass tally of a session's traffic sources.
#[derive(Debug, Clone, Default)]
pub struct SourceTally {
    ordinal: u64,
    declaration: Option<SourcesDeclaration>,
    monitoring: Option<serde_json::Value>,
    llm_requests: u64,
    traffic_exchanges: HashSet<Vec<u8>>,
    /// The remote launches, by capture-session id.
    launches: BTreeMap<String, Launch>,
}

impl SourceTally {
    /// An empty tally.
    pub fn new() -> Self {
        Self::default()
    }

    /// A tally of a whole event list.
    pub fn of_events<'a>(events: impl IntoIterator<Item = &'a SessionEvent>) -> Self {
        let mut tally = Self::new();
        for event in events {
            tally.observe(event);
        }
        tally
    }

    /// Count one event.
    pub fn observe(&mut self, event: &SessionEvent) {
        self.ordinal += 1;
        let ordinal = self.ordinal;
        match event {
            SessionEvent::LlmRequest(_) => self.llm_requests += 1,
            SessionEvent::LlmTraffic(chunk) => {
                self.traffic_exchanges.insert(chunk.exchange_id.clone());
            }
            _ => match TrafficSourceEvent::from_event(event) {
                Some(TrafficSourceEvent::Sources(declaration)) => {
                    if let Some(proxy) = &declaration.proxy_capture {
                        let launch =
                            self.launches.entry(proxy.capture_session_id.clone()).or_default();
                        launch.proxy.in_use = true;
                        launch.tunnels.in_use |= declaration.relay_tunnels.is_some();
                    }
                    self.declaration = Some(declaration);
                }
                Some(TrafficSourceEvent::Monitoring(monitoring)) => {
                    self.monitoring = Some(monitoring);
                }
                // The view ignores a batch with a malformed id, so the tally
                // does too: its records are then not counted as read.
                Some(TrafficSourceEvent::ProxyRequests(batch))
                    if is_valid_capture_session_id(&batch.capture_session_id) =>
                {
                    self.launches.entry(batch.capture_session_id.clone()).or_default().proxy.batch(
                        ordinal,
                        batch.records.iter().map(|record| record.seq),
                        batch.is_final,
                    );
                }
                Some(TrafficSourceEvent::RelayTunnels(batch)) => {
                    self.launches
                        .entry(batch.capture_session_id.clone())
                        .or_default()
                        .tunnels
                        .batch(
                            ordinal,
                            batch.records.iter().map(|record| record.seq),
                            batch.is_final,
                        );
                }
                Some(TrafficSourceEvent::Status(status)) => {
                    let apply = |launch: &mut Launch| {
                        let delivery = match status.source.as_str() {
                            SOURCE_PROXY_CAPTURE => &mut launch.proxy,
                            SOURCE_RELAY_TUNNELS => &mut launch.tunnels,
                            _ => return,
                        };
                        delivery.in_use = true;
                        delivery.status = Some((ordinal, status.clone()));
                    };
                    if status.capture_session_id.is_empty() {
                        // An unattributed status stands for every launch.
                        if self.launches.is_empty() {
                            self.launches.insert(String::new(), Launch::default());
                        }
                        self.launches.values_mut().for_each(apply);
                    } else {
                        apply(self.launches.entry(status.capture_session_id.clone()).or_default());
                    }
                }
                // A batch with a malformed id (see above), or no traffic event.
                Some(TrafficSourceEvent::ProxyRequests(_)) | None => {}
            },
        }
    }

    fn own_capture(&self) -> OwnCapture {
        if let Some(declaration) = &self.declaration {
            if declaration.recording == "off" {
                return match declaration.off_reason.as_deref() {
                    Some(OFF_MONITORING_DISABLED) => OwnCapture::MonitoringOff,
                    _ => OwnCapture::CaptureOff,
                };
            }
            return match declaration.session_events.capture.as_str() {
                CAPTURE_LOCAL_MITM => OwnCapture::Captured,
                CAPTURE_REMOTE_RELAY => OwnCapture::RemoteRelay,
                CAPTURE_NONE => OwnCapture::CaptureOff,
                _ => OwnCapture::Unknown,
            };
        }
        // Without a declaration only disabled monitoring settles anything:
        // a recording that claims (or denies) capture may still have been a
        // remote-relay launch, whose traffic only the proxy holds.
        match &self.monitoring {
            Some(monitoring)
                if monitoring.get("enabled") == Some(&serde_json::Value::Bool(false)) =>
            {
                OwnCapture::MonitoringOff
            }
            _ => OwnCapture::Unknown,
        }
    }

    /// The session's own records: every `LlmRequest`, or every captured
    /// exchange when there are more of those (a cap can cut the requests).
    fn own_records(&self) -> u64 {
        self.llm_requests.max(self.traffic_exchanges.len() as u64)
    }

    /// Records delivered by the remote proxy, over every launch.
    pub fn proxy_records(&self) -> u64 {
        self.launches.values().map(|launch| launch.proxy.records.len() as u64).sum()
    }

    /// Records delivered by the relay, over every launch.
    pub fn tunnel_records(&self) -> u64 {
        self.launches.values().map(|launch| launch.tunnels.records.len() as u64).sum()
    }

    /// The availability report. `session_ended` tells a source that has not
    /// finished reporting (`pending`) from one that never will
    /// (`unreachable`).
    pub fn report(&self, session_ended: bool, redactor: &TrafficRedactor) -> TrafficAvailability {
        let own_capture = self.own_capture();
        let own_records = self.own_records();
        let own = SourceReport {
            kind: SourceKind::SessionEvents,
            records: own_records,
            ..match (own_records > 0, own_capture) {
                (true, _) => state(SourceState::Read),
                (false, OwnCapture::MonitoringOff) => {
                    with_reason(SourceState::Off, reason::RECORDING_OFF)
                }
                (false, OwnCapture::CaptureOff) => {
                    with_reason(SourceState::Off, reason::CAPTURE_OFF)
                }
                (false, OwnCapture::RemoteRelay) => state(SourceState::NotApplicable),
                (false, OwnCapture::Captured) if session_ended => state(SourceState::Empty),
                (false, OwnCapture::Captured) => state(SourceState::Pending),
                // Nothing settles it: the overall state says so.
                (false, OwnCapture::Unknown) => state(SourceState::Empty),
            }
        };
        let proxy = self.remote_report(SourceKind::ProxyCapture, session_ended, |launch| {
            &launch.proxy
        });
        let tunnels = self.remote_report(SourceKind::RelayTunnels, session_ended, |launch| {
            &launch.tunnels
        });

        let proxy_records = proxy.records;
        let tunnel_records = tunnels.records;
        let sources = vec![own, proxy, tunnels];
        let blocked = sources.iter().find(|source| source.state == SourceState::Unreachable);
        let pending = sources.iter().find(|source| source.state == SourceState::Pending);

        let (state, code, detail) = if !self.traffic_exchanges.is_empty() {
            (
                AvailabilityState::Bodies,
                reason::CAPTURED,
                format!(
                    "Request and response bodies were captured for {}.",
                    plural(self.traffic_exchanges.len() as u64, "exchange")
                ),
            )
        } else if own_records > 0 {
            (
                AvailabilityState::Metadata,
                reason::METADATA_ONLY,
                format!(
                    "{} recorded without bodies; bodies are captured with \
                     [monitoring] record-llm-traffic-in-ahr = true.",
                    if own_records == 1 {
                        "1 LLM call was".to_string()
                    } else {
                        format!("{own_records} LLM calls were")
                    }
                ),
            )
        } else if proxy_records + tunnel_records > 0 {
            (
                AvailabilityState::Metadata,
                reason::PROXY_METADATA_ONLY,
                format!(
                    "The remote LLM proxy logged {} and the device relay {}; \
                     the proxy records no bodies.",
                    plural(proxy_records, "request"),
                    plural(tunnel_records, "connection"),
                ),
            )
        } else if let Some(blocked) = blocked {
            (
                AvailabilityState::Unknown,
                reason::SOURCE_UNREACHABLE,
                format!(
                    "Nothing was read from {}{}; it may hold this session's traffic.",
                    source_name(blocked.kind),
                    blocked
                        .detail
                        .as_deref()
                        .map(|detail| format!(" ({detail})"))
                        .unwrap_or_default()
                ),
            )
        } else if let Some(pending) = pending {
            (
                AvailabilityState::Unknown,
                reason::SOURCE_PENDING,
                format!(
                    "The session is running and {} has not finished reporting.",
                    source_name(pending.kind)
                ),
            )
        } else {
            match own_capture {
                OwnCapture::MonitoringOff => (
                    AvailabilityState::None,
                    reason::RECORDING_OFF,
                    "Monitoring was disabled for this session, so no LLM traffic was recorded."
                        .to_string(),
                ),
                OwnCapture::CaptureOff => (
                    AvailabilityState::None,
                    reason::CAPTURE_OFF,
                    "Request capture did not run for this session (it was not requested, or \
                     the agent has no capture route), so no LLM traffic was recorded."
                        .to_string(),
                ),
                OwnCapture::Unknown => (
                    AvailabilityState::Unknown,
                    reason::SOURCES_NOT_DECLARED,
                    "Nothing was found in this server's records. The recording does not say \
                     where else its requests went, so a remote LLM proxy may hold them."
                        .to_string(),
                ),
                OwnCapture::Captured | OwnCapture::RemoteRelay => (
                    AvailabilityState::None,
                    reason::NO_REQUESTS,
                    "This session made no LLM requests: every source it used was read and \
                     held none."
                        .to_string(),
                ),
            }
        };
        TrafficAvailability {
            state,
            reason: code.to_string(),
            // Composed from counts and codes, plus producer-sent detail that
            // was redacted with the source reports below.
            detail: redactor.redact_text(&detail).text,
            sources: sources
                .into_iter()
                .map(|source| SourceReport {
                    reason: source.reason.map(|text| redactor.redact_text(&text).text),
                    detail: source.detail.map(|text| redactor.redact_text(&text).text),
                    ..source
                })
                .collect(),
        }
    }

    /// One remote source over every launch: records are summed; the state is
    /// the worst that still matters: any launch read wins (with another
    /// launch's failure attached), then a failure, then one still pending,
    /// then a finished empty launch.
    fn remote_report(
        &self,
        kind: SourceKind,
        session_ended: bool,
        delivery: impl Fn(&Launch) -> &Delivery,
    ) -> SourceReport {
        let reports: Vec<SourceReport> = self
            .launches
            .values()
            .filter_map(|launch| delivery(launch).state(session_ended))
            .collect();
        let records =
            self.launches.values().map(|launch| delivery(launch).records.len() as u64).sum();
        let first = |state: SourceState| reports.iter().find(|report| report.state == state);
        let failure = first(SourceState::Unreachable);
        let mut report = if let Some(read) = first(SourceState::Read) {
            SourceReport {
                reason: read.reason.clone().or_else(|| failure.and_then(|f| f.reason.clone())),
                detail: read.detail.clone().or_else(|| failure.and_then(|f| f.detail.clone())),
                ..state(SourceState::Read)
            }
        } else if let Some(blocked) = first(SourceState::Unreachable) {
            blocked.clone()
        } else if let Some(pending) = first(SourceState::Pending) {
            pending.clone()
        } else if first(SourceState::Empty).is_some() {
            state(SourceState::Empty)
        } else {
            state(SourceState::NotApplicable)
        };
        report.kind = kind;
        report.records = records;
        report
    }
}

fn state(state: SourceState) -> SourceReport {
    SourceReport {
        state,
        ..SourceReport::default()
    }
}

fn with_reason(state: SourceState, code: &str) -> SourceReport {
    SourceReport {
        state,
        reason: Some(code.to_string()),
        ..SourceReport::default()
    }
}

fn source_name(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::SessionEvents => "the session's own capture",
        SourceKind::ProxyCapture => "the remote LLM proxy's capture log",
        SourceKind::RelayTunnels => "the device relay's tunnel log",
    }
}

/// `n` and its noun, with an `s` unless `n` is 1.
fn plural(n: u64, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}
