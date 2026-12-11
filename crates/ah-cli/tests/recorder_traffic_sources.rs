// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LLM Traffic Sources M3: the recorder writes the traffic-source events and
//! sends them to the daemon (`specs/LLM-Traffic-Sources.md` § "To the hub",
//! § "The sources declaration").
//!
//! The layer is the real `ah agent record`, in both shapes (the foreground
//! recorder the direct launchers run, and the headless passthrough recorder
//! the REST executor runs). The daemon is the daemon's own
//! `RecordingAggregator` behind the pid file the recorder discovers it by
//! (`common/daemon_stand_in.rs`), writing the session's `events.ahr` — the copy
//! the daemon uploads to a hub — with a REST server reading that recording.
//! The recorder's own recording is written elsewhere, so whatever the REST
//! server reports came through the daemon.
//!
//! The one stand-in is the capture on the notification socket. A real relay
//! needs a remote proxy and a real capture wrapper a provider; both are
//! covered by their own suites (`llm-api-proxy` `relay_traffic_report`,
//! `ah-command-trace-e2e-tests` `transparent_capture_ahr`). This one binds the
//! socket the recorder is told to attach to and writes the notifications those
//! wrappers write, in their wire format (length-prefixed SSZ
//! `ExpectedEventRequest`s). Its traffic is synthetic: provider-shaped records
//! with no credential.
//!
//! Each test writes one log under the system temp directory and names it on
//! failure.

#![cfg(unix)]

#[path = "common/daemon_stand_in.rs"]
mod daemon_stand_in;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_core::expected_events_client::{
    ExpectedEventRequest, LlmApiCallData, LlmTrafficData, TrafficSourceRecordsData,
    llm_traffic_kinds,
};
use ah_rest_api_contract::SessionEvent;
use ah_rest_api_contract::llm_traffic_sources::{
    CAPTURE_LOCAL_MITM, CAPTURE_NONE, CAPTURE_REMOTE_RELAY, KIND_MONITORING_CAPABILITIES,
    KIND_PROXY_REQUESTS, KIND_RELAY_TUNNELS, KIND_SOURCES, OFF_CAPTURE_NOT_REQUESTED,
    OFF_MONITORING_DISABLED, ProxyCaptureSource, ProxyRequestRecord, ProxyRequestsBatch,
    RelayTunnelRecord, RelayTunnelsBatch, RelayTunnelsSource, SourcesDeclaration,
    TrafficSourceEvent,
};
use daemon_stand_in::services;
use ssz::Encode as _;
use tokio::io::AsyncWriteExt as _;

/// One recorded launch takes a few seconds; generous for a loaded host.
const LAUNCH_DEADLINE: Duration = Duration::from_secs(120);

/// The capture session the stand-in relay reports for.
const CAPTURE_SESSION: &str = "0f3c2b1a-5d6e-4f70-8a9b-c0d1e2f3a4b5";

/// A per-test log, named on failure.
struct TestLog {
    path: PathBuf,
    text: String,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "recorder-traffic-sources-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        Self {
            path,
            text: String::new(),
        }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        self.text.push_str(line.as_ref());
        self.text.push('\n');
        let _ = std::fs::write(&self.path, &self.text);
    }

    fn context(&self) -> String {
        format!(
            "log={} ({} bytes)",
            self.path.display(),
            std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
        )
    }
}

/// The two recorder shapes.
#[derive(Clone, Copy, Debug)]
enum Shape {
    Foreground,
    Passthrough,
}

/// What stands on the notification socket.
enum Capture {
    /// Nothing binds it: no capture wrapper ran.
    Absent,
    /// A wrapper that writes these notifications, then closes.
    Sends(Vec<ExpectedEventRequest>),
}

/// One launch.
struct Launch<'a> {
    test: &'a str,
    shape: Shape,
    capture: Capture,
    /// Extra `ah agent record` flags.
    flags: &'a [&'a str],
    /// Extra recorder environment.
    env: Vec<(&'a str, String)>,
}

/// What a launch left behind.
struct Recorded {
    /// The daemon's `events.ahr`: what the hub is sent.
    daemon: Vec<SessionEvent>,
    /// The recorder's own recording.
    recording: Vec<SessionEvent>,
    /// The daemon REST server's availability for the session.
    availability: serde_json::Value,
    /// The daemon REST server's traffic list for the session.
    list: serde_json::Value,
    log: TestLog,
}

fn wire(event: &TrafficSourceEvent) -> ExpectedEventRequest {
    ExpectedEventRequest::TrafficSourceRecords(TrafficSourceRecordsData {
        // The relay sends none: the recorder knows its session.
        session_id: Vec::new(),
        kind: event.kind().as_bytes().to_vec(),
        payload: event.payload_json(),
        sent_at_ns: 1,
    })
}

/// What the device relay of a remote-relay launch sends
/// (`llm-api-proxy` `remote/traffic_report.rs`): its declaration, then the
/// proxy's records and the relay's tunnel records, each final.
fn relay_notifications() -> Vec<ExpectedEventRequest> {
    let record = |seq: u64| ProxyRequestRecord {
        seq,
        at: "2026-11-06T10:00:01.000Z".to_string(),
        method: "POST".to_string(),
        host: "api.anthropic.com".to_string(),
        path: "/v1/messages".to_string(),
        status: 200,
        request_bytes: 10,
        response_bytes: 20,
        latency_ms: 300,
        account: "work".to_string(),
        login_rejected: false,
    };
    [
        TrafficSourceEvent::Sources(SourcesDeclaration {
            proxy_capture: Some(ProxyCaptureSource {
                origin: "https://proxy.test:8443".to_string(),
                capture_session_id: CAPTURE_SESSION.to_string(),
            }),
            relay_tunnels: Some(RelayTunnelsSource { declared: true }),
            ..SourcesDeclaration::own_capture(CAPTURE_REMOTE_RELAY, false)
        }),
        TrafficSourceEvent::ProxyRequests(ProxyRequestsBatch {
            capture_session_id: CAPTURE_SESSION.to_string(),
            records: vec![record(1), record(2)],
            is_final: true,
        }),
        TrafficSourceEvent::RelayTunnels(RelayTunnelsBatch {
            capture_session_id: CAPTURE_SESSION.to_string(),
            records: vec![RelayTunnelRecord {
                seq: 1,
                time: "2026-11-06T10:00:00.000Z".to_string(),
                method: "CONNECT".to_string(),
                target: "api.anthropic.com:443".to_string(),
                host: Some("api.anthropic.com".to_string()),
                route: "remote_proxy".to_string(),
                outcome: "tunnelled".to_string(),
                status: 200,
                ..RelayTunnelRecord::default()
            }],
            is_final: true,
        }),
    ]
    .iter()
    .map(wire)
    .collect()
}

/// What a local capture wrapper sends for one exchange: its declaration, the
/// call's `LlmRequest` notification and one body chunk.
fn local_capture_notifications() -> Vec<ExpectedEventRequest> {
    vec![
        wire(&TrafficSourceEvent::Sources(
            SourcesDeclaration::own_capture(CAPTURE_LOCAL_MITM, true),
        )),
        ExpectedEventRequest::LlmApiCall(LlmApiCallData {
            model: b"claude-sonnet-test".to_vec(),
            message_count: 2,
            input_tokens: 10,
            output_tokens: 1,
            raw_usage_json: br#"{"input_tokens":10,"output_tokens":1}"#.to_vec(),
            response_summary: b"ok".to_vec(),
            provider_host: b"api.anthropic.com".to_vec(),
            ..LlmApiCallData::default()
        }),
        ExpectedEventRequest::LlmTraffic(LlmTrafficData {
            exchange_id: b"x-local-1".to_vec(),
            kind: llm_traffic_kinds::REQUEST,
            chunk_index: 0,
            chunk_count: 1,
            head_json: br#"{"method":"POST","path":"/v1/messages"}"#.to_vec(),
            body: br#"{"messages":[]}"#.to_vec(),
            exchange_bytes: 64,
            ..LlmTrafficData::default()
        }),
    ]
}

/// Bind `socket`, accept the recorder, write `notifications` and close.
fn serve_capture(
    socket: &Path,
    notifications: Vec<ExpectedEventRequest>,
) -> tokio::task::JoinHandle<std::io::Result<()>> {
    let mut listener = ah_ipc::IpcListener::bind(socket).expect("bind the notification socket");
    tokio::spawn(async move {
        let mut stream = listener.accept().await?;
        for request in notifications {
            let frame = request.as_ssz_bytes();
            let length = u32::try_from(frame.len()).expect("a frame within u32");
            stream.write_all(&length.to_le_bytes()).await?;
            stream.write_all(&frame).await?;
        }
        stream.flush().await?;
        Ok(())
    })
}

fn kind_of(event: &SessionEvent) -> Option<&[u8]> {
    match event {
        SessionEvent::Orchestration(orchestration) => Some(orchestration.kind.as_slice()),
        _ => None,
    }
}

fn of_kind<'a>(events: &'a [SessionEvent], kind: &str) -> Vec<&'a SessionEvent> {
    events.iter().filter(|event| kind_of(event) == Some(kind.as_bytes())).collect()
}

fn declarations(events: &[SessionEvent]) -> Vec<SourcesDeclaration> {
    events
        .iter()
        .filter_map(|event| match TrafficSourceEvent::from_event(event) {
            Some(TrafficSourceEvent::Sources(declaration)) => Some(declaration),
            _ => None,
        })
        .collect()
}

fn count(events: &[SessionEvent], wanted: fn(&SessionEvent) -> bool) -> usize {
    events.iter().filter(|event| wanted(event)).count()
}

async fn get_json(url: &str) -> serde_json::Value {
    let response = reqwest::Client::new().get(url).send().await.expect("GET");
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    serde_json::from_str(&text)
        .unwrap_or_else(|_| serde_json::json!({ "status": status.as_u16(), "body": text }))
}

/// Record a stand-in agent that runs until the capture has written what it
/// sends, and return what the daemon and the recording hold.
async fn record(launch: Launch<'_>) -> Recorded {
    let mut log = TestLog::new(launch.test);
    // Short and under the temp directory: Unix socket paths are bounded.
    let tmp = tempfile::Builder::new().prefix("rts-").tempdir().expect("tempdir");
    let home = tmp.path().join("h");
    let (_services, url, task, pid, control) = services(&home).await;
    let session_id = format!("rts-{}", launch.test);
    // Not under the recordings directory: what the REST server reads is the
    // daemon's copy only.
    let out = tmp.path().join("own").join("recording.ahr");
    std::fs::create_dir_all(out.parent().expect("parent")).expect("own dir");
    let socket = tmp.path().join("n.sock");
    let released = tmp.path().join("released");

    // How many of the capture's notifications the daemon is sent: everything
    // but the body chunks.
    let forwarded = match &launch.capture {
        Capture::Absent => 0,
        Capture::Sends(notifications) => notifications
            .iter()
            .filter(|request| !matches!(request, ExpectedEventRequest::LlmTraffic(_)))
            .count(),
    };
    let capture = match launch.capture {
        Capture::Absent => None,
        Capture::Sends(notifications) => Some(serve_capture(&socket, notifications)),
    };
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .args(["agent", "record", "--headless", "--session-id", &session_id])
        .args(match launch.shape {
            Shape::Foreground => &[][..],
            Shape::Passthrough => &["--passthrough"][..],
        })
        .args(launch.flags)
        .arg("--task-manager-socket")
        .arg(&task)
        .arg("--notification-socket")
        .arg(&socket)
        .arg("--out-file")
        .arg(&out)
        // The agent runs until the capture is done (or for at most 30 s).
        .args([
            "--",
            "sh",
            "-c",
            "i=0; while [ ! -e \"$0\" ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done",
        ])
        .arg(&released)
        .env("AH_HOME", &home)
        .env("AH_DAEMON_PID_FILE", &pid)
        .env("AH_DAEMON_CONTROL_SOCK", &control)
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_TASK_MANAGER_DIRECT_SOCKET")
        .env_remove("AH_NOTIFICATION_SOCKET")
        .env_remove("AH_RECORD_LLM_PROXY")
        .env_remove("AH_RECORD_LLM_ROUTE_RESOLVED")
        .env_remove("AH_REQUEST_CAPTURE")
        .env_remove("AH_REQUEST_CAPTURE_ACTIVE")
        .envs(launch.env.iter().map(|(key, value)| (key, value)))
        .current_dir(tmp.path())
        .kill_on_drop(true);
    let recorder = command.spawn().expect("spawn ah agent record");
    let events_ahr = home.join("recordings").join(&session_id).join("events.ahr");

    if let Some(capture) = capture {
        match tokio::time::timeout(LAUNCH_DEADLINE, capture).await {
            Ok(Ok(Ok(()))) => log.record("the capture delivered its notifications"),
            other => log.record(format!("the capture did not deliver: {other:?}")),
        }
        // The agent runs until the daemon holds what the recorder forwards
        // of the capture's notifications (or the wait gives up, and the
        // assertions below say what is missing).
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let held = ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr)
                .unwrap_or_default()
                .iter()
                .filter(|event| match event {
                    SessionEvent::LlmRequest(_) => true,
                    SessionEvent::Orchestration(orchestration) => {
                        TrafficSourceEvent::is_traffic_source_kind(&orchestration.kind)
                            && orchestration.kind != KIND_MONITORING_CAPABILITIES.as_bytes()
                    }
                    _ => false,
                })
                .count();
            if held >= forwarded || tokio::time::Instant::now() >= deadline {
                log.record(format!("the daemon holds {held} of {forwarded} forwarded"));
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    std::fs::write(&released, b"").expect("release the agent");
    let output = tokio::time::timeout(LAUNCH_DEADLINE, recorder.wait_with_output())
        .await
        .expect("the recorder finished in time")
        .expect("the recorder ran");
    log.record(format!(
        "recorder: {}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    assert!(
        output.status.success(),
        "the recorder failed; {}",
        log.context()
    );

    // The daemon applies the recorder's last events asynchronously.
    let mut daemon = Vec::new();
    for _ in 0..100 {
        daemon =
            ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr).unwrap_or_default();
        let ended = daemon.iter().any(
            |event| matches!(event, SessionEvent::Status(status) if status.status.is_terminal()),
        );
        if ended {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let recording =
        ah_rest_server::ahr_events::reconstruct_session_events(&out).unwrap_or_default();
    let base = format!("{url}/api/v1/sessions/{session_id}/llm-traffic");
    let availability = get_json(&format!("{base}/availability")).await;
    let list = get_json(&format!("{base}?inference=false")).await;
    log.record(format!("daemon events: {daemon:#?}"));
    log.record(format!("recording events: {recording:#?}"));
    log.record(format!("availability: {availability}"));
    log.record(format!("list: {list}"));
    Recorded {
        daemon,
        recording,
        availability,
        list,
        log,
    }
}

/// LTS M3 (the milestone's `recorder_forwards_traffic_source_events_to_the_daemon`):
/// a remote-relay launch's traffic-source records reach both the recording and
/// the daemon, with the monitoring record, and the daemon's copy alone is
/// enough to report the session's proxy-served requests (metadata), not
/// "unknown". The recorder adds no declaration of its own: the relay's is the
/// launch's.
async fn relay_records_reach_the_daemon(test: &str, shape: Shape) {
    let recorded = record(Launch {
        test,
        shape,
        capture: Capture::Sends(relay_notifications()),
        flags: &[],
        // As a direct launcher hands them over for a remote-relay launch.
        env: vec![
            (
                "AH_RECORD_LLM_PROXY",
                format!(
                    r#"{{"url":"https://proxy.test:8443","capture_session_id":"{CAPTURE_SESSION}"}}"#
                ),
            ),
            ("AH_RECORD_LLM_ROUTE_RESOLVED", "1".to_string()),
        ],
    })
    .await;
    let context = recorded.log.context();
    for (copy, events) in [
        ("daemon", &recorded.daemon),
        ("recording", &recorded.recording),
    ] {
        // Once each: in particular no recorder declaration follows the
        // relay's (a reader applies the last one).
        for kind in [KIND_SOURCES, KIND_PROXY_REQUESTS, KIND_RELAY_TUNNELS] {
            assert_eq!(
                of_kind(events, kind).len(),
                1,
                "the {copy} holds the relay's {kind} once; {context}"
            );
        }
        assert!(
            !of_kind(events, KIND_MONITORING_CAPABILITIES).is_empty(),
            "the {copy} holds the monitoring record; {context}"
        );
        let declared = declarations(events);
        assert_eq!(
            declared[0].session_events.capture, CAPTURE_REMOTE_RELAY,
            "the {copy}'s only declaration is the relay's; {context}"
        );
    }
    assert_eq!(
        recorded.availability["state"], "metadata",
        "the daemon's copy reports the proxy's requests; {context}"
    );
    assert_eq!(
        recorded.availability["reason"], "proxy_metadata_only",
        "{context}"
    );
    let ids: Vec<&str> = recorded.list["exchanges"]
        .as_array()
        .map(|exchanges| exchanges.iter().filter_map(|e| e["id"].as_str()).collect())
        .unwrap_or_default();
    assert_eq!(
        ids,
        [
            format!("proxy-{CAPTURE_SESSION}-1"),
            format!("proxy-{CAPTURE_SESSION}-2")
        ],
        "{context}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recorder_forwards_traffic_source_events_to_the_daemon() {
    relay_records_reach_the_daemon("relay-fg", Shape::Foreground).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn passthrough_recorder_forwards_traffic_source_events_to_the_daemon() {
    relay_records_reach_the_daemon("relay-pt", Shape::Passthrough).await;
}

/// A local capture's declaration and its `LlmRequest` reach the daemon; its
/// bodies stay in the recording (§ "To the hub").
async fn local_capture_reaches_the_daemon_without_bodies(test: &str, shape: Shape) {
    let recorded = record(Launch {
        test,
        shape,
        capture: Capture::Sends(local_capture_notifications()),
        flags: &[],
        // A direct launcher's: the route resolved local, so only an attached
        // wrapper keeps the recorder from declaring capture none at the end.
        env: vec![("AH_RECORD_LLM_ROUTE_RESOLVED", "1".to_string())],
    })
    .await;
    let context = recorded.log.context();
    let is_request = |event: &SessionEvent| matches!(event, SessionEvent::LlmRequest(_));
    let is_body = |event: &SessionEvent| matches!(event, SessionEvent::LlmTraffic(_));
    assert_eq!(
        count(&recorded.daemon, is_request),
        1,
        "the daemon gets the LlmRequest; {context}"
    );
    assert_eq!(
        count(&recorded.daemon, is_body),
        0,
        "bodies never reach the daemon; {context}"
    );
    assert_eq!(
        count(&recorded.recording, is_request),
        1,
        "the recording keeps the LlmRequest; {context}"
    );
    let declared = declarations(&recorded.daemon);
    assert_eq!(
        declared.len(),
        1,
        "one declaration, the wrapper's; {context}"
    );
    assert_eq!(
        declared[0].session_events.capture, CAPTURE_LOCAL_MITM,
        "{context}"
    );
    assert_eq!(recorded.availability["state"], "metadata", "{context}");
    assert_eq!(
        recorded.availability["reason"], "metadata_only",
        "{context}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_capture_reaches_the_daemon_without_bodies_foreground() {
    local_capture_reaches_the_daemon_without_bodies("local-fg", Shape::Foreground).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_capture_reaches_the_daemon_without_bodies_passthrough() {
    local_capture_reaches_the_daemon_without_bodies("local-pt", Shape::Passthrough).await;
}

/// A launch whose monitoring is disabled declares recording off, and the
/// daemon's copy alone says so: `none`, `recording_off` (LTS-AREQ2's gray
/// button on a hub).
async fn no_monitoring_declares_recording_off(test: &str, shape: Shape) {
    let recorded = record(Launch {
        test,
        shape,
        capture: Capture::Absent,
        flags: &["--no-monitoring"],
        env: Vec::new(),
    })
    .await;
    let context = recorded.log.context();
    for (copy, events) in [
        ("daemon", &recorded.daemon),
        ("recording", &recorded.recording),
    ] {
        let declared = declarations(events);
        assert_eq!(
            declared.len(),
            1,
            "the {copy} holds one declaration; {context}"
        );
        assert_eq!(declared[0].recording, "off", "{context}");
        assert_eq!(
            declared[0].off_reason.as_deref(),
            Some(OFF_MONITORING_DISABLED),
            "{context}"
        );
    }
    assert_eq!(recorded.availability["state"], "none", "{context}");
    assert_eq!(
        recorded.availability["reason"], "recording_off",
        "{context}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_monitoring_declares_recording_off_foreground() {
    no_monitoring_declares_recording_off("off-fg", Shape::Foreground).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_monitoring_declares_recording_off_passthrough() {
    no_monitoring_declares_recording_off("off-pt", Shape::Passthrough).await;
}

/// What a monitored launch whose notification socket no capture wrapper
/// ever bound declares, by what its launcher said of the route and the
/// capture setting.
enum Unbound {
    /// A direct launcher resolved the route: local (`llm_route_resolved`).
    ResolvedLocal,
    /// Nobody resolved the route: a recorded `ah agent start` may have gone
    /// remote out of the recorder's sight.
    Unresolved,
    /// A direct launcher resolved a remote-relay route, and the relay never
    /// attached.
    ResolvedRemote,
    /// The route resolved local, and request capture is turned off.
    CaptureDisabled,
}

/// A monitored launch whose notification socket no capture wrapper bound.
/// With the route resolved local it declares, once the session ends, that
/// capture did not run (`none`, `capture_off`); while a capture could still
/// attach it declares nothing. A launch that may be remote-relay is never
/// declared by the recorder, so it stays `unknown`, not `none`: the proxy may
/// hold its traffic. Capture turned off is declared at start.
async fn an_unbound_capture_declares(test: &str, shape: Shape, case: Unbound) {
    let resolved = ("AH_RECORD_LLM_ROUTE_RESOLVED", "1".to_string());
    let env = match case {
        Unbound::ResolvedLocal => vec![resolved],
        Unbound::Unresolved => Vec::new(),
        Unbound::ResolvedRemote => vec![
            resolved,
            (
                "AH_RECORD_LLM_PROXY",
                format!(
                    r#"{{"url":"https://proxy.test:8443","capture_session_id":"{CAPTURE_SESSION}"}}"#
                ),
            ),
        ],
        Unbound::CaptureDisabled => vec![resolved, ("AH_REQUEST_CAPTURE", "0".to_string())],
    };
    let recorded = record(Launch {
        test,
        shape,
        capture: Capture::Absent,
        flags: &[],
        env,
    })
    .await;
    let context = recorded.log.context();
    let declared = declarations(&recorded.daemon);
    match case {
        Unbound::ResolvedLocal => {
            assert_eq!(declared.len(), 1, "one declaration; {context}");
            assert_eq!(declared[0].recording, "on", "{context}");
            assert_eq!(
                declared[0].session_events.capture, CAPTURE_NONE,
                "{context}"
            );
            assert_eq!(recorded.availability["state"], "none", "{context}");
            assert_eq!(recorded.availability["reason"], "capture_off", "{context}");
        }
        Unbound::Unresolved | Unbound::ResolvedRemote => {
            assert!(
                declared.is_empty(),
                "a launch that may be remote-relay is not declared by the recorder; {context}"
            );
            assert_eq!(
                recorded.availability["state"], "unknown",
                "never none while a relay may hold the traffic; {context}"
            );
        }
        Unbound::CaptureDisabled => {
            assert_eq!(declared.len(), 1, "one declaration, at start; {context}");
            assert_eq!(declared[0].recording, "off", "{context}");
            assert_eq!(
                declared[0].off_reason.as_deref(),
                Some(OFF_CAPTURE_NOT_REQUESTED),
                "{context}"
            );
            assert_eq!(recorded.availability["state"], "none", "{context}");
            assert_eq!(recorded.availability["reason"], "capture_off", "{context}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unbound_capture_declares_capture_none_foreground() {
    an_unbound_capture_declares("none-fg", Shape::Foreground, Unbound::ResolvedLocal).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unbound_capture_declares_capture_none_passthrough() {
    an_unbound_capture_declares("none-pt", Shape::Passthrough, Unbound::ResolvedLocal).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unresolved_route_is_not_declared_uncaptured_foreground() {
    an_unbound_capture_declares("unres-fg", Shape::Foreground, Unbound::Unresolved).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unresolved_route_is_not_declared_uncaptured_passthrough() {
    an_unbound_capture_declares("unres-pt", Shape::Passthrough, Unbound::Unresolved).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unattached_relay_is_not_declared_uncaptured_foreground() {
    an_unbound_capture_declares("remote-fg", Shape::Foreground, Unbound::ResolvedRemote).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unattached_relay_is_not_declared_uncaptured_passthrough() {
    an_unbound_capture_declares("remote-pt", Shape::Passthrough, Unbound::ResolvedRemote).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn capture_turned_off_declares_capture_not_requested_foreground() {
    an_unbound_capture_declares("nocap-fg", Shape::Foreground, Unbound::CaptureDisabled).await;
}
