// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's traffic sources and their availability
//! (`specs/LLM-Traffic-Sources.md` § "Tests").
//!
//! No mock objects: the inputs are real `SessionEvent`s in the shapes the
//! device writes (`llm_traffic_sources`, `llm_proxy_requests`,
//! `relay_tunnels`, `llm_traffic_source_status` and the recorder's
//! `monitoring_capabilities` Orchestration events), built with the contract's
//! own encoder. The "secrets" are fabricated strings in the formats the
//! redaction detectors recognise, planted to prove they never reach an output.

use ah_credentials::traffic_redaction::TrafficRedactor;
use ah_llm_traffic::sources::{SourceTally, reason};
use ah_llm_traffic::{
    ApiKind, AvailabilityState, BodiesState, ExchangeOrigin, SourceKind, SourceState,
    TrafficAvailability, TrafficFilter, TrafficLinks, TrafficView,
};
use ah_rest_api_contract::llm_traffic_sources::{
    ProxyCaptureSource, ProxyRequestRecord, ProxyRequestsBatch, RelayTunnelRecord,
    RelayTunnelsBatch, RelayTunnelsSource, SOURCE_PROXY_CAPTURE, SOURCES_SCHEMA,
    SessionEventsSource, SourceStatus, SourcesDeclaration, TrafficSourceEvent,
};
use ah_rest_api_contract::{SessionEvent, SessionLlmRequestEvent};

/// Fabricated, detector-shaped values (not real credentials).
const FAKE_ANTHROPIC_KEY: &str = "sk-ant-api03-Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As";

const CS1: &str = "cs-1";
const CS2: &str = "cs-2";

fn event(source: TrafficSourceEvent) -> SessionEvent {
    source.to_event(Some("s-1"), 1_793_959_200)
}

/// A remote-relay launch's declaration, for capture session `cs`.
fn relay_launch(cs: &str) -> SessionEvent {
    event(TrafficSourceEvent::Sources(SourcesDeclaration {
        schema: SOURCES_SCHEMA,
        recording: "on".to_string(),
        session_events: SessionEventsSource {
            capture: "remote-relay".to_string(),
            bodies: false,
        },
        proxy_capture: Some(ProxyCaptureSource {
            origin: "https://proxy.test:8443".to_string(),
            capture_session_id: cs.to_string(),
        }),
        relay_tunnels: Some(RelayTunnelsSource { declared: true }),
        off_reason: None,
    }))
}

fn declaration(capture: &str) -> SessionEvent {
    event(TrafficSourceEvent::Sources(SourcesDeclaration {
        schema: SOURCES_SCHEMA,
        recording: "on".to_string(),
        session_events: SessionEventsSource {
            capture: capture.to_string(),
            bodies: false,
        },
        ..SourcesDeclaration::default()
    }))
}

fn recording_off(off_reason: &str) -> SessionEvent {
    event(TrafficSourceEvent::Sources(SourcesDeclaration {
        schema: SOURCES_SCHEMA,
        recording: "off".to_string(),
        off_reason: Some(off_reason.to_string()),
        ..SourcesDeclaration::default()
    }))
}

fn monitoring(value: serde_json::Value) -> SessionEvent {
    event(TrafficSourceEvent::Monitoring(value))
}

fn proxy_record(seq: u64, path: &str, status: u16) -> ProxyRequestRecord {
    ProxyRequestRecord {
        seq,
        at: "2026-11-06T10:00:01.500Z".to_string(),
        method: "POST".to_string(),
        host: "api.anthropic.com".to_string(),
        path: path.to_string(),
        status,
        request_bytes: 1200,
        response_bytes: 3400,
        latency_ms: 900,
        account: "work".to_string(),
        login_rejected: false,
    }
}

fn proxy_batch(cs: &str, records: Vec<ProxyRequestRecord>, is_final: bool) -> SessionEvent {
    event(TrafficSourceEvent::ProxyRequests(ProxyRequestsBatch {
        capture_session_id: cs.to_string(),
        records,
        is_final,
    }))
}

fn tunnel(seq: u64, outcome: &str, status: u16, detail: Option<&str>) -> RelayTunnelRecord {
    RelayTunnelRecord {
        seq,
        time: format!("2026-11-06T10:00:00.{seq:03}Z"),
        method: "CONNECT".to_string(),
        target: "api.anthropic.com:443".to_string(),
        host: Some("api.anthropic.com".to_string()),
        route: "remote_proxy".to_string(),
        outcome: outcome.to_string(),
        status,
        code: (status != 200).then(|| "remote_relay_proxy_unreachable".to_string()),
        cause: None,
        detail: detail.map(str::to_string),
    }
}

fn tunnels(cs: &str, records: Vec<RelayTunnelRecord>, is_final: bool) -> SessionEvent {
    event(TrafficSourceEvent::RelayTunnels(RelayTunnelsBatch {
        capture_session_id: cs.to_string(),
        records,
        is_final,
    }))
}

fn unreachable_proxy(cs: &str, detail: &str) -> SessionEvent {
    event(TrafficSourceEvent::Status(SourceStatus {
        source: SOURCE_PROXY_CAPTURE.to_string(),
        capture_session_id: cs.to_string(),
        state: "unreachable".to_string(),
        reason: "proxy_log_unreachable".to_string(),
        detail: Some(detail.to_string()),
    }))
}

fn llm_request() -> SessionEvent {
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"claude-sonnet".to_vec(),
        message_count: 2,
        response_summary: b"ok".to_vec(),
        has_tool_calls: false,
        usage: None,
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: 1_793_959_200,
        capture: None,
    })
}

fn availability(events: &[SessionEvent], ended: bool) -> TrafficAvailability {
    let report = SourceTally::of_events(events).report(ended, &TrafficRedactor::default());
    // LTS-AREQ1: only `none` may say there is no traffic, whatever the case.
    if report.state != AvailabilityState::None {
        assert!(
            !report.detail.to_ascii_lowercase().contains("no llm traffic"),
            "a {:?} report says there is none: {}",
            report.state,
            report.detail
        );
    }
    report
}

fn source(report: &TrafficAvailability, kind: SourceKind) -> &ah_llm_traffic::SourceReport {
    report
        .sources
        .iter()
        .find(|source| source.kind == kind)
        .expect("every source is reported")
}

/// Each reason code from the events that produce it; "none" only where it is
/// established (LTS-AREQ1).
#[test]
fn llm_traffic_availability_reason_codes() {
    // The operator's report: a remote-relay session whose traffic only the
    // proxy and the relay hold. Before this spec the page said "none".
    let report = availability(
        &[
            relay_launch(CS1),
            proxy_batch(CS1, vec![proxy_record(1, "/v1/messages", 200)], true),
            tunnels(CS1, vec![tunnel(1, "tunnelled", 200, None)], true),
        ],
        true,
    );
    assert_eq!(report.state, AvailabilityState::Metadata);
    assert_eq!(report.reason, reason::PROXY_METADATA_ONLY);
    assert_eq!(
        source(&report, SourceKind::ProxyCapture).state,
        SourceState::Read
    );
    assert_eq!(source(&report, SourceKind::ProxyCapture).records, 1);
    assert_eq!(source(&report, SourceKind::RelayTunnels).records, 1);
    assert_eq!(
        source(&report, SourceKind::SessionEvents).state,
        SourceState::NotApplicable
    );

    // Refused tunnels alone are traffic too (LTS-AREQ4).
    let report = availability(
        &[
            relay_launch(CS1),
            proxy_batch(CS1, Vec::new(), true),
            tunnels(CS1, vec![tunnel(1, "refused", 502, None)], true),
        ],
        true,
    );
    assert_eq!(report.state, AvailabilityState::Metadata);

    // The proxy's log could not be read: never "none".
    let report = availability(
        &[
            relay_launch(CS1),
            unreachable_proxy(CS1, "connection refused"),
        ],
        true,
    );
    assert_eq!(report.state, AvailabilityState::Unknown);
    assert_eq!(report.reason, reason::SOURCE_UNREACHABLE);
    let proxy = source(&report, SourceKind::ProxyCapture);
    assert_eq!(proxy.state, SourceState::Unreachable);
    assert_eq!(proxy.reason.as_deref(), Some("proxy_log_unreachable"));
    assert!(
        report.detail.contains("connection refused"),
        "{}",
        report.detail
    );

    // A later final read supersedes the failure: established, none.
    let report = availability(
        &[
            relay_launch(CS1),
            unreachable_proxy(CS1, "connection refused"),
            proxy_batch(CS1, Vec::new(), true),
            tunnels(CS1, Vec::new(), true),
        ],
        true,
    );
    assert_eq!(report.state, AvailabilityState::None);
    assert_eq!(report.reason, reason::NO_REQUESTS);

    // Empty periodic batches while the session runs: still pending, never
    // none (the agent is only idle). After the session ended without the
    // final batches: unreachable, not delivered.
    let idle = [
        relay_launch(CS1),
        proxy_batch(CS1, Vec::new(), false),
        tunnels(CS1, Vec::new(), false),
    ];
    let report = availability(&idle, false);
    assert_eq!(report.state, AvailabilityState::Unknown);
    assert_eq!(report.reason, reason::SOURCE_PENDING);
    assert_eq!(
        source(&report, SourceKind::ProxyCapture).state,
        SourceState::Pending
    );
    let report = availability(&idle, true);
    assert_eq!(report.state, AvailabilityState::Unknown);
    assert_eq!(
        source(&report, SourceKind::ProxyCapture).reason.as_deref(),
        Some(reason::NOT_DELIVERED)
    );

    // Declared, nothing delivered yet.
    let report = availability(&[relay_launch(CS1)], false);
    assert_eq!(report.reason, reason::SOURCE_PENDING);

    // A restart: the first launch finished empty, the second never reported.
    // The second may hold the traffic, so not none.
    let restart = [
        relay_launch(CS1),
        proxy_batch(CS1, Vec::new(), true),
        tunnels(CS1, Vec::new(), true),
        relay_launch(CS2),
    ];
    assert_eq!(availability(&restart, false).reason, reason::SOURCE_PENDING);
    assert_eq!(
        availability(&restart, true).reason,
        reason::SOURCE_UNREACHABLE
    );
    // A late final batch of the first launch does not cancel the second's
    // failure.
    let restart_failed = [
        relay_launch(CS1),
        relay_launch(CS2),
        unreachable_proxy(CS2, "timed out"),
        proxy_batch(CS1, Vec::new(), true),
        tunnels(CS1, Vec::new(), true),
        tunnels(CS2, Vec::new(), true),
    ];
    assert_eq!(
        availability(&restart_failed, true).reason,
        reason::SOURCE_UNREACHABLE
    );

    // Recording off, by the declaration and by the monitoring record.
    for events in [
        vec![recording_off("monitoring_disabled")],
        vec![monitoring(
            serde_json::json!({ "enabled": false, "llm_request_capture": false }),
        )],
    ] {
        let report = availability(&events, true);
        assert_eq!(report.state, AvailabilityState::None, "{events:?}");
        assert_eq!(report.reason, reason::RECORDING_OFF);
        assert_eq!(
            source(&report, SourceKind::SessionEvents).state,
            SourceState::Off
        );
    }

    // Capture off is settled only by a declaration.
    for events in [
        vec![recording_off("capture_not_requested")],
        vec![declaration("none")],
    ] {
        let report = availability(&events, true);
        assert_eq!(report.state, AvailabilityState::None, "{events:?}");
        assert_eq!(report.reason, reason::CAPTURE_OFF);
    }

    // Without a declaration, a monitoring record that claims or denies
    // capture settles nothing: the launch may have been a remote relay.
    for claim in [true, false] {
        let report = availability(
            &[monitoring(
                serde_json::json!({ "enabled": true, "llm_request_capture": claim }),
            )],
            true,
        );
        assert_eq!(report.state, AvailabilityState::Unknown, "claim {claim}");
        assert_eq!(report.reason, reason::SOURCES_NOT_DECLARED);
    }

    // A local capture that ran and saw nothing: none, once the session ended.
    let local = [declaration("local-mitm")];
    assert_eq!(availability(&local, true).reason, reason::NO_REQUESTS);
    assert_eq!(availability(&local, false).reason, reason::SOURCE_PENDING);

    // Metadata from the session's own capture.
    let report = availability(&[declaration("local-mitm"), llm_request()], true);
    assert_eq!(report.state, AvailabilityState::Metadata);
    assert_eq!(report.reason, reason::METADATA_ONLY);

    // A recording with nothing at all: unknown, never none.
    let report = availability(&[], true);
    assert_eq!(report.state, AvailabilityState::Unknown);
    assert_eq!(report.reason, reason::SOURCES_NOT_DECLARED);

    // Records read, then a later read failed: read, with the failure shown.
    let report = availability(
        &[
            relay_launch(CS1),
            proxy_batch(CS1, vec![proxy_record(1, "/v1/messages", 200)], false),
            unreachable_proxy(CS1, "connection reset"),
        ],
        true,
    );
    let proxy = source(&report, SourceKind::ProxyCapture);
    assert_eq!(proxy.state, SourceState::Read);
    assert_eq!(proxy.reason.as_deref(), Some("proxy_log_unreachable"));
}

/// Proxy records are metadata-only exchanges with stable ids, and the path
/// decides inference; a record delivered twice is one exchange; a restarted
/// relay's tunnels are kept apart from the first launch's.
#[test]
fn llm_traffic_proxy_records_become_metadata_exchanges() {
    let events = vec![
        relay_launch(CS1),
        proxy_batch(
            CS1,
            vec![
                proxy_record(1, "/v1/messages", 200),
                proxy_record(2, "/api/oauth/profile", 200),
            ],
            false,
        ),
        // Redelivered after a reconnect, plus a new failing call.
        proxy_batch(
            CS1,
            vec![
                proxy_record(2, "/api/oauth/profile", 200),
                proxy_record(3, "/v1/messages", 429),
            ],
            true,
        ),
        tunnels(
            CS1,
            vec![
                tunnel(2, "refused", 502, None),
                tunnel(1, "tunnelled", 200, None),
            ],
            true,
        ),
        // A second launch numbers its tunnels from 1 again.
        relay_launch(CS2),
        tunnels(CS2, vec![tunnel(1, "tunnelled", 200, None)], true),
        proxy_batch(CS2, Vec::new(), true),
        // A malformed capture-session id is ignored, never made an id.
        proxy_batch("../x", vec![proxy_record(1, "/v1/messages", 200)], true),
    ];
    let mut view = TrafficView::from_event_list(&events);
    view.set_session_ended(true);
    let all = TrafficFilter {
        inference: false,
        ..TrafficFilter::default()
    };
    let list = view.list("s-1", &all, TrafficLinks::default());
    let ids: Vec<&str> = list.exchanges.iter().map(|summary| summary.id.as_str()).collect();
    assert_eq!(ids, ["proxy-cs-1-1", "proxy-cs-1-2", "proxy-cs-1-3"]);

    let first = &list.exchanges[0];
    assert_eq!(first.origin, ExchangeOrigin::RemoteProxy);
    assert_eq!(first.bodies, BodiesState::Absent);
    assert!(first.inference);
    assert_eq!(first.api, ApiKind::AnthropicMessages);
    assert_eq!(first.account.as_deref(), Some("work"));
    assert_eq!(first.status, Some(200));
    assert_eq!(first.duration_ms, Some(900));
    assert_eq!(first.ended_at_ms, Some(1_793_959_201_500));
    assert_eq!(first.started_at_ms, Some(1_793_959_200_600));
    assert!(
        !list.exchanges[1].inference,
        "a non-inference route goes to the other thread"
    );
    assert_eq!(
        list.exchanges[2].state,
        ah_llm_traffic::ExchangeState::Error
    );

    // The default filter shows inference calls only.
    let inference_only = view.list("s-1", &TrafficFilter::default(), TrafficLinks::default());
    assert_eq!(inference_only.exchanges.len(), 2);

    // The same ids however the history is re-read.
    let again = TrafficView::from_event_list(&events).list("s-1", &all, TrafficLinks::default());
    assert_eq!(
        again.exchanges.iter().map(|summary| summary.id.clone()).collect::<Vec<_>>(),
        ids
    );

    assert_eq!(list.tunnels.len(), 3, "both launches' tunnel 1 are kept");
    assert_eq!(
        list.tunnels.iter().filter(|tunnel| tunnel.refused).count(),
        1
    );
    assert_eq!(list.availability.state, AvailabilityState::Metadata);
    assert_eq!(
        source(&list.availability, SourceKind::ProxyCapture).records,
        3
    );
    assert_eq!(
        source(&list.availability, SourceKind::RelayTunnels).records,
        3
    );

    // A live push of a proxy batch upserts its exchanges.
    let mut live = TrafficView::new();
    let updates = live.push(
        1,
        &proxy_batch(
            CS1,
            vec![
                proxy_record(1, "/v1/messages", 200),
                proxy_record(2, "/v1/messages", 200),
            ],
            false,
        ),
    );
    let upserted = updates
        .iter()
        .filter(|update| matches!(update, ah_llm_traffic::TrafficUpdate::Exchange(_)))
        .count();
    assert_eq!(upserted, 2);
}

/// LTS-AREQ5: a planted key in a proxy path's query, a path segment, a host,
/// an account and a method, in a tunnel's target, code, cause and detail, and
/// in a source status's reason and detail reaches no list, detail or
/// availability text.
#[test]
fn llm_traffic_sources_redact_planted_credentials() {
    let mut planted = proxy_record(1, &format!("/v1/messages?key={FAKE_ANTHROPIC_KEY}"), 200);
    planted.account = format!("acct-{FAKE_ANTHROPIC_KEY}");
    planted.method = format!("POST{FAKE_ANTHROPIC_KEY}");
    let mut second = proxy_record(2, &format!("/v1/{FAKE_ANTHROPIC_KEY}/messages"), 200);
    second.host = format!("{FAKE_ANTHROPIC_KEY}.example");
    let mut leaky_tunnel = tunnel(
        1,
        "refused",
        502,
        Some(&format!("dial failed: {FAKE_ANTHROPIC_KEY}")),
    );
    leaky_tunnel.target = format!("{FAKE_ANTHROPIC_KEY}.example:443");
    leaky_tunnel.cause = Some(format!("cause {FAKE_ANTHROPIC_KEY}"));
    leaky_tunnel.code = Some(format!("code_{FAKE_ANTHROPIC_KEY}"));
    let leaky_status = event(TrafficSourceEvent::Status(SourceStatus {
        source: SOURCE_PROXY_CAPTURE.to_string(),
        capture_session_id: CS1.to_string(),
        state: "unreachable".to_string(),
        reason: format!("reason_{FAKE_ANTHROPIC_KEY}"),
        detail: Some(format!("read failed with {FAKE_ANTHROPIC_KEY}")),
    }));
    let events = vec![relay_launch(CS1), leaky_status];
    // The status alone: its reason and detail are in the availability.
    let report = TrafficView::from_event_list(&events).availability();
    let report_json = serde_json::to_string(&report).expect("json");
    assert!(!report_json.contains(FAKE_ANTHROPIC_KEY), "{report_json}");
    assert!(report.detail.contains("read failed"), "{}", report.detail);

    let mut events = events;
    events.push(proxy_batch(CS1, vec![planted, second], true));
    events.push(tunnels(CS1, vec![leaky_tunnel], true));
    let mut view = TrafficView::from_event_list(&events);
    let all = TrafficFilter {
        inference: false,
        ..TrafficFilter::default()
    };
    let list = view.list("s-1", &all, TrafficLinks::default());
    let mut outputs = vec![serde_json::to_string(&list).expect("json")];
    for summary in &list.exchanges {
        outputs
            .push(serde_json::to_string(&view.detail(&summary.id).expect("detail")).expect("json"));
    }
    for output in outputs {
        assert!(
            !output.contains(FAKE_ANTHROPIC_KEY),
            "a planted key reached an output: {output}"
        );
    }
    assert!(list.exchanges[0].redactions > 0);
}

/// The declarations the device writes for a launch without a relay
/// (`specs/LLM-Traffic-Sources.md` § "The sources declaration", M3), built with
/// the contract's own constructors, settle availability as the reason table
/// says. A launch's recorder also writes a monitoring record that claims
/// capture whenever anything bound its notification socket, the relay
/// included; the declaration, not that claim, decides.
#[test]
fn llm_traffic_own_capture_declarations_settle_availability() {
    use ah_rest_api_contract::llm_traffic_sources::{
        CAPTURE_LOCAL_MITM, CAPTURE_NONE, OFF_CAPTURE_NOT_REQUESTED, OFF_MONITORING_DISABLED,
    };
    let declared =
        |declaration: SourcesDeclaration| event(TrafficSourceEvent::Sources(declaration));
    let claims_capture = monitoring(serde_json::json!({
        "enabled": true, "llm_request_capture": true,
    }));

    for (declaration, expected) in [
        (
            SourcesDeclaration::recording_off(OFF_MONITORING_DISABLED),
            reason::RECORDING_OFF,
        ),
        (
            SourcesDeclaration::recording_off(OFF_CAPTURE_NOT_REQUESTED),
            reason::CAPTURE_OFF,
        ),
        (
            SourcesDeclaration::own_capture(CAPTURE_NONE, false),
            reason::CAPTURE_OFF,
        ),
        (
            SourcesDeclaration::own_capture(CAPTURE_LOCAL_MITM, false),
            reason::NO_REQUESTS,
        ),
    ] {
        let report = availability(
            &[claims_capture.clone(), declared(declaration.clone())],
            true,
        );
        assert_eq!(report.state, AvailabilityState::None, "{declaration:?}");
        assert_eq!(report.reason, expected, "{declaration:?}");
    }

    // A local capture that has not reported while the session runs is
    // pending, never none.
    let running = availability(
        &[declared(SourcesDeclaration::own_capture(
            CAPTURE_LOCAL_MITM,
            true,
        ))],
        false,
    );
    assert_eq!(running.state, AvailabilityState::Unknown);
    assert_eq!(running.reason, reason::SOURCE_PENDING);

    // Its requests make it metadata.
    let captured = availability(
        &[
            declared(SourcesDeclaration::own_capture(CAPTURE_LOCAL_MITM, false)),
            llm_request(),
        ],
        true,
    );
    assert_eq!(captured.state, AvailabilityState::Metadata);
    assert_eq!(captured.reason, reason::METADATA_ONLY);
}
