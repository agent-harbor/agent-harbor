// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session events that carry a session's LLM traffic sources
//! (`specs/LLM-Traffic-Sources.md`).
//!
//! A session's traffic can be held in three places: its own events
//! (`LlmRequest`, `LlmTraffic`), the remote LLM proxy's capture-session log on
//! the proxy host, and the device relay's tunnel log. The device records the
//! last two, and which sources it uses, as `SessionEvent::Orchestration`
//! events with a JSON payload, so they travel wherever the session's events
//! go (the daemon's `events.ahr`, and from it the hub) and no SSZ layout
//! changes (`specs/Live-Upgrades.md` LU-AREQ7).
//!
//! The payload types live here, beside the event types, so the producers (the
//! relay wrapper in `llm-api-proxy`, the recorder) and the reader (the
//! `ah-llm-traffic` visualizer model) share one definition without depending
//! on each other.

use serde::{Deserialize, Serialize};

use crate::types::{SessionEvent, SessionOrchestrationEvent};

/// `kind` of the sources declaration ([`SourcesDeclaration`]).
pub const KIND_SOURCES: &str = "llm_traffic_sources";
/// `kind` of a batch of the remote proxy's request records ([`ProxyRequestsBatch`]).
pub const KIND_PROXY_REQUESTS: &str = "llm_proxy_requests";
/// `kind` of a batch of the relay's tunnel records ([`RelayTunnelsBatch`]).
pub const KIND_RELAY_TUNNELS: &str = "relay_tunnels";
/// `kind` of a source's status report ([`SourceStatus`]).
pub const KIND_SOURCE_STATUS: &str = "llm_traffic_source_status";
/// `kind` of the recorder's monitoring capability record, whose
/// `payload.monitoring` settles availability for a launch that declares no
/// sources.
pub const KIND_MONITORING_CAPABILITIES: &str = "monitoring_capabilities";

/// The declaration's current schema version.
pub const SOURCES_SCHEMA: u32 = 1;

/// Source names, as [`SourceStatus::source`] and the availability report
/// spell them.
pub const SOURCE_SESSION_EVENTS: &str = "session-events";
/// The remote proxy's capture-session log.
pub const SOURCE_PROXY_CAPTURE: &str = "proxy-capture";
/// The device relay's tunnel log.
pub const SOURCE_RELAY_TUNNELS: &str = "relay-tunnels";

/// `sessionEvents.capture` of a launch a local capture wrapper (the MITM
/// `llm-api-proxy`) runs: the session's own events hold its requests.
pub const CAPTURE_LOCAL_MITM: &str = "local-mitm";
/// `sessionEvents.capture` of a remote-relay launch: the device sees only
/// tunnels, and the remote proxy holds the requests.
pub const CAPTURE_REMOTE_RELAY: &str = "remote-relay";
/// `sessionEvents.capture` of a monitored launch that no capture wrapper runs
/// (the agent has no capture route, or the wrapper could not start).
pub const CAPTURE_NONE: &str = "none";

/// `offReason` of a launch whose monitoring was disabled (`--no-monitoring`).
pub const OFF_MONITORING_DISABLED: &str = "monitoring_disabled";
/// `offReason` of a monitored launch whose request capture was turned off.
pub const OFF_CAPTURE_NOT_REQUESTED: &str = "capture_not_requested";

/// Longest capture-session id a reader accepts. The proxy issues UUIDs (36
/// characters); the bound only keeps a malformed producer from growing ids.
pub const MAX_CAPTURE_SESSION_ID_LEN: usize = 64;

/// Whether `id` is a well-formed capture-session id: 1 to
/// [`MAX_CAPTURE_SESSION_ID_LEN`] ASCII letters, digits and `-`. Readers
/// build exchange ids and URLs from it, so anything else is ignored.
pub fn is_valid_capture_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_CAPTURE_SESSION_ID_LEN
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Which sources a launch uses (`kind` [`KIND_SOURCES`]).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcesDeclaration {
    /// [`SOURCES_SCHEMA`].
    pub schema: u32,
    /// `on`, or `off` when monitoring or request capture was turned off.
    pub recording: String,
    /// With `recording: off`: `monitoring_disabled` or `capture_not_requested`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off_reason: Option<String>,
    /// What the session's own events capture.
    #[serde(default)]
    pub session_events: SessionEventsSource,
    /// The remote proxy's capture session, for a remote-relay launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_capture: Option<ProxyCaptureSource>,
    /// The relay's tunnel log, for a remote-relay launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_tunnels: Option<RelayTunnelsSource>,
}

impl SourcesDeclaration {
    /// A launch with recording on, whose own events capture as `capture`
    /// ([`CAPTURE_LOCAL_MITM`] or [`CAPTURE_NONE`]) and which uses no remote
    /// source.
    pub fn own_capture(capture: &str, bodies: bool) -> Self {
        Self {
            schema: SOURCES_SCHEMA,
            recording: "on".to_string(),
            session_events: SessionEventsSource {
                capture: capture.to_string(),
                bodies,
            },
            ..Self::default()
        }
    }

    /// A launch that records no traffic by design, for `off_reason`
    /// ([`OFF_MONITORING_DISABLED`] or [`OFF_CAPTURE_NOT_REQUESTED`]).
    pub fn recording_off(off_reason: &str) -> Self {
        Self {
            schema: SOURCES_SCHEMA,
            recording: "off".to_string(),
            off_reason: Some(off_reason.to_string()),
            session_events: SessionEventsSource {
                capture: CAPTURE_NONE.to_string(),
                bodies: false,
            },
            ..Self::default()
        }
    }
}

/// The session-events source of a [`SourcesDeclaration`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEventsSource {
    /// `local-mitm`, `remote-relay` (the device sees only tunnels) or `none`.
    pub capture: String,
    /// Whether `LlmTraffic` bodies are recorded.
    #[serde(default)]
    pub bodies: bool,
}

/// The proxy-capture source of a [`SourcesDeclaration`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyCaptureSource {
    /// The remote proxy's origin (`https://host:port`).
    pub origin: String,
    /// The capture session that holds the session's requests.
    pub capture_session_id: String,
}

/// The relay-tunnels source of a [`SourcesDeclaration`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayTunnelsSource {
    /// Always true when present.
    pub declared: bool,
}

/// One request the remote proxy served for a capture session: a line of its
/// `requests.jsonl`, as its read route serves it. Metadata only: no body and
/// no header value is ever logged.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyRequestRecord {
    /// 1-based line number in the capture session's log.
    pub seq: u64,
    /// When the exchange finished (RFC 3339).
    pub at: String,
    /// The request method.
    pub method: String,
    /// The provider host.
    pub host: String,
    /// The request path, without its query.
    pub path: String,
    /// The upstream status.
    pub status: u16,
    /// Request body size.
    #[serde(default)]
    pub request_bytes: u64,
    /// Response body size.
    #[serde(default)]
    pub response_bytes: u64,
    /// Upstream latency.
    #[serde(default)]
    pub latency_ms: u64,
    /// The proxy-host account the request was presented as.
    #[serde(default)]
    pub account: String,
    /// The answer the proxy passed on to the agent was the provider refusing
    /// the agent's login: a provider `401` that was not the proxy's own
    /// answer nor the organization refusal (NI-AREQ3,
    /// `specs/Session-Activity-States.md` § An expired login). The recorder
    /// applies it to the session's activity. Absent (false) otherwise, and
    /// from proxies that predate it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub login_rejected: bool,
}

/// A batch of [`ProxyRequestRecord`]s (`kind` [`KIND_PROXY_REQUESTS`]).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyRequestsBatch {
    /// The capture session the records are from.
    pub capture_session_id: String,
    /// The records, in `seq` order.
    pub records: Vec<ProxyRequestRecord>,
    /// The batch the wrapper sends after the agent exited: the source was
    /// read to its end. Until a final batch arrives, a source that sent only
    /// empty batches is still `pending`, never `empty`.
    #[serde(default, rename = "final")]
    pub is_final: bool,
}

/// One request the device relay answered: a line of its tunnel log
/// (`relay-tunnels.jsonl`), numbered.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayTunnelRecord {
    /// 1-based order in which the relay recorded it.
    pub seq: u64,
    /// When (RFC 3339, milliseconds).
    pub time: String,
    /// `CONNECT` for every tunnel.
    pub method: String,
    /// `host:port`, or a scheme and authority.
    pub target: String,
    /// The target's host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// `remote_proxy`, `device` or `none`.
    pub route: String,
    /// `tunnelled` or `refused`.
    pub outcome: String,
    /// The status the agent was answered.
    pub status: u16,
    /// The refusal's error code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The refusal's cause in a few words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// More detail on a refusal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// A batch of [`RelayTunnelRecord`]s (`kind` [`KIND_RELAY_TUNNELS`]).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayTunnelsBatch {
    /// The capture session of the relay launch that logged them: `seq`
    /// restarts at 1 in each launch, so records are told apart by both.
    #[serde(default)]
    pub capture_session_id: String,
    /// The records, in `seq` order.
    pub records: Vec<RelayTunnelRecord>,
    /// The batch sent after the agent exited ([`ProxyRequestsBatch::is_final`]).
    #[serde(default, rename = "final")]
    pub is_final: bool,
}

/// A source's status (`kind` [`KIND_SOURCE_STATUS`]): sent when a source
/// could not be read. A later record from the same source supersedes it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStatus {
    /// [`SOURCE_PROXY_CAPTURE`] or [`SOURCE_RELAY_TUNNELS`].
    pub source: String,
    /// The capture session (relay launch) the status is about.
    #[serde(default)]
    pub capture_session_id: String,
    /// `unreachable` (the only state a producer reports today).
    pub state: String,
    /// A stable code (`proxy_log_unreachable`, `proxy_log_refused`, …).
    pub reason: String,
    /// One sentence; carries no secret (redacted again when served).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// One traffic-source event, decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrafficSourceEvent {
    /// [`KIND_SOURCES`].
    Sources(SourcesDeclaration),
    /// [`KIND_PROXY_REQUESTS`].
    ProxyRequests(ProxyRequestsBatch),
    /// [`KIND_RELAY_TUNNELS`].
    RelayTunnels(RelayTunnelsBatch),
    /// [`KIND_SOURCE_STATUS`].
    Status(SourceStatus),
    /// [`KIND_MONITORING_CAPABILITIES`]: `payload.monitoring`.
    Monitoring(serde_json::Value),
}

impl TrafficSourceEvent {
    /// The event's `kind`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Sources(_) => KIND_SOURCES,
            Self::ProxyRequests(_) => KIND_PROXY_REQUESTS,
            Self::RelayTunnels(_) => KIND_RELAY_TUNNELS,
            Self::Status(_) => KIND_SOURCE_STATUS,
            Self::Monitoring(_) => KIND_MONITORING_CAPABILITIES,
        }
    }

    /// Decode a session event; `None` for any other event, and for a
    /// traffic-source event whose payload does not parse (a newer schema
    /// this build cannot read is skipped, never misread).
    pub fn from_event(event: &SessionEvent) -> Option<Self> {
        let SessionEvent::Orchestration(orchestration) = event else {
            return None;
        };
        let payload = orchestration.payload.as_deref()?;
        match orchestration.kind.as_slice() {
            kind if kind == KIND_SOURCES.as_bytes() => {
                serde_json::from_slice(payload).ok().map(Self::Sources)
            }
            kind if kind == KIND_PROXY_REQUESTS.as_bytes() => {
                serde_json::from_slice(payload).ok().map(Self::ProxyRequests)
            }
            kind if kind == KIND_RELAY_TUNNELS.as_bytes() => {
                serde_json::from_slice(payload).ok().map(Self::RelayTunnels)
            }
            kind if kind == KIND_SOURCE_STATUS.as_bytes() => {
                serde_json::from_slice(payload).ok().map(Self::Status)
            }
            kind if kind == KIND_MONITORING_CAPABILITIES.as_bytes() => {
                let value: serde_json::Value = serde_json::from_slice(payload).ok()?;
                value.get("monitoring").cloned().map(Self::Monitoring)
            }
            _ => None,
        }
    }

    /// The session event carrying this payload, stamped `timestamp` (Unix
    /// seconds, as every recorder event).
    pub fn to_event(&self, session_id: Option<&str>, timestamp: u64) -> SessionEvent {
        Self::event_of(self.kind(), self.payload_json(), session_id, timestamp)
    }

    /// The JSON payload the event carries for this record.
    pub fn payload_json(&self) -> Vec<u8> {
        match self {
            Self::Sources(value) => serde_json::to_vec(value),
            Self::ProxyRequests(value) => serde_json::to_vec(value),
            Self::RelayTunnels(value) => serde_json::to_vec(value),
            Self::Status(value) => serde_json::to_vec(value),
            Self::Monitoring(value) => {
                serde_json::to_vec(&serde_json::json!({ "monitoring": value }))
            }
        }
        // Plain structs of strings and numbers always serialize.
        .unwrap_or_default()
    }

    /// Whether `kind` is one of this module's event kinds, the recorder's
    /// monitoring record included: the events a hub needs to compute a
    /// session's availability. Judged by the kind alone, so a caller on a hot
    /// path parses no payload.
    pub fn is_traffic_source_kind(kind: &[u8]) -> bool {
        [
            KIND_SOURCES,
            KIND_PROXY_REQUESTS,
            KIND_RELAY_TUNNELS,
            KIND_SOURCE_STATUS,
            KIND_MONITORING_CAPABILITIES,
        ]
        .iter()
        .any(|known| known.as_bytes() == kind)
    }

    /// The session event of a record that arrived as `kind` and its JSON
    /// `payload` (the recorder's form: the device relay sends them so over
    /// the notification socket). `None` for a kind that is not a traffic
    /// source's, or a payload that does not decode as one, so nothing else
    /// can be injected through this path.
    pub fn event_from_wire(
        kind: &[u8],
        payload: &[u8],
        session_id: Option<&str>,
        timestamp: u64,
    ) -> Option<SessionEvent> {
        let kind = std::str::from_utf8(kind).ok()?;
        // The monitoring capability record is the recorder's own; a relay
        // never sends it.
        if kind == KIND_MONITORING_CAPABILITIES {
            return None;
        }
        let event = Self::event_of(kind, payload.to_vec(), session_id, timestamp);
        Self::from_event(&event).is_some().then_some(event)
    }

    fn event_of(
        kind: &str,
        payload: Vec<u8>,
        session_id: Option<&str>,
        timestamp: u64,
    ) -> SessionEvent {
        SessionEvent::Orchestration(SessionOrchestrationEvent {
            kind: kind.as_bytes().to_vec(),
            target_session_id: session_id.map(|id| id.as_bytes().to_vec()),
            description: None,
            payload: Some(payload),
            timestamp,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relays_wire_record_becomes_only_a_traffic_source_event() {
        let batch = TrafficSourceEvent::ProxyRequests(ProxyRequestsBatch {
            capture_session_id: "cs-1".to_string(),
            records: Vec::new(),
            is_final: true,
        });
        let event = TrafficSourceEvent::event_from_wire(
            batch.kind().as_bytes(),
            &batch.payload_json(),
            Some("s-1"),
            9,
        )
        .expect("a proxy batch is accepted");
        assert_eq!(TrafficSourceEvent::from_event(&event), Some(batch));

        // The recorder's own monitoring record cannot be forged through it,
        // nor any other kind, nor a payload that does not decode.
        let monitoring = TrafficSourceEvent::Monitoring(serde_json::json!({ "enabled": false }));
        assert!(
            TrafficSourceEvent::event_from_wire(
                monitoring.kind().as_bytes(),
                &monitoring.payload_json(),
                None,
                0
            )
            .is_none()
        );
        assert!(
            TrafficSourceEvent::event_from_wire(b"milestone_updated", b"{}", None, 0).is_none()
        );
        assert!(
            TrafficSourceEvent::event_from_wire(KIND_RELAY_TUNNELS.as_bytes(), b"[]", None, 0)
                .is_none()
        );
    }

    #[test]
    fn traffic_source_events_round_trip_through_orchestration() {
        let events = [
            TrafficSourceEvent::Sources(SourcesDeclaration {
                schema: SOURCES_SCHEMA,
                recording: "on".to_string(),
                session_events: SessionEventsSource {
                    capture: "remote-relay".to_string(),
                    bodies: false,
                },
                proxy_capture: Some(ProxyCaptureSource {
                    origin: "https://proxy.test:8443".to_string(),
                    capture_session_id: "cs-1".to_string(),
                }),
                relay_tunnels: Some(RelayTunnelsSource { declared: true }),
                ..SourcesDeclaration::default()
            }),
            TrafficSourceEvent::ProxyRequests(ProxyRequestsBatch {
                capture_session_id: "cs-1".to_string(),
                records: vec![ProxyRequestRecord {
                    seq: 1,
                    path: "/v1/messages".to_string(),
                    ..ProxyRequestRecord::default()
                }],
                is_final: true,
            }),
            TrafficSourceEvent::Status(SourceStatus {
                source: SOURCE_PROXY_CAPTURE.to_string(),
                capture_session_id: "cs-1".to_string(),
                state: "unreachable".to_string(),
                reason: "proxy_log_unreachable".to_string(),
                detail: None,
            }),
            TrafficSourceEvent::Monitoring(serde_json::json!({ "enabled": false })),
        ];
        for event in events {
            let session_event = event.to_event(Some("s-1"), 7);
            assert_eq!(TrafficSourceEvent::from_event(&session_event), Some(event));
        }
    }

    #[test]
    fn every_kind_of_this_module_is_known_by_its_kind_alone() {
        let declaration =
            TrafficSourceEvent::Sources(SourcesDeclaration::own_capture(CAPTURE_LOCAL_MITM, true));
        let monitoring = TrafficSourceEvent::Monitoring(serde_json::json!({ "enabled": true }));
        for kind in [
            declaration.kind(),
            monitoring.kind(),
            KIND_PROXY_REQUESTS,
            KIND_RELAY_TUNNELS,
            KIND_SOURCE_STATUS,
        ] {
            assert!(
                TrafficSourceEvent::is_traffic_source_kind(kind.as_bytes()),
                "{kind}"
            );
        }
        assert!(!TrafficSourceEvent::is_traffic_source_kind(
            b"session_metadata"
        ));
        assert!(!TrafficSourceEvent::is_traffic_source_kind(b""));
    }

    /// The declarations a recorder and a local capture wrapper write travel
    /// the wire as a relay's does, and say what the spec says they say.
    #[test]
    fn the_own_capture_declarations_round_trip() {
        for declaration in [
            SourcesDeclaration::own_capture(CAPTURE_LOCAL_MITM, true),
            SourcesDeclaration::own_capture(CAPTURE_NONE, false),
            SourcesDeclaration::recording_off(OFF_MONITORING_DISABLED),
            SourcesDeclaration::recording_off(OFF_CAPTURE_NOT_REQUESTED),
        ] {
            assert_eq!(declaration.schema, SOURCES_SCHEMA);
            assert!(declaration.proxy_capture.is_none() && declaration.relay_tunnels.is_none());
            let event = TrafficSourceEvent::Sources(declaration);
            let wire = TrafficSourceEvent::event_from_wire(
                event.kind().as_bytes(),
                &event.payload_json(),
                None,
                0,
            )
            .expect("a declaration is accepted from the wire");
            assert_eq!(TrafficSourceEvent::from_event(&wire), Some(event));
        }
        let off =
            TrafficSourceEvent::Sources(SourcesDeclaration::recording_off(OFF_MONITORING_DISABLED));
        let json: serde_json::Value = serde_json::from_slice(&off.payload_json()).expect("json");
        assert_eq!(json["recording"], "off");
        assert_eq!(json["offReason"], "monitoring_disabled");
        assert_eq!(json["sessionEvents"]["capture"], "none");
    }

    #[test]
    fn an_unparseable_traffic_source_payload_is_skipped() {
        let event = SessionEvent::Orchestration(SessionOrchestrationEvent {
            kind: KIND_PROXY_REQUESTS.as_bytes().to_vec(),
            target_session_id: None,
            description: None,
            payload: Some(b"{\"records\": 3}".to_vec()),
            timestamp: 0,
        });
        assert_eq!(TrafficSourceEvent::from_event(&event), None);
    }
}
