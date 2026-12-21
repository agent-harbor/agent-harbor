// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of Antigravity CLI's experiment-flag edit
//! (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § "Antigravity CLI's
//! experiment flag"). No mocks: the edit is a pure function of the answer,
//! the ledger is a real file, and the session events are read back from a
//! real Unix socket in the task manager's wire format. The MITM-level tests
//! (the request never changed, HTTP/1.1 and HTTP/2) are in `crate::mitm`'s
//! tests.

use std::io::Write as _;
use std::path::PathBuf;

#[cfg(unix)]
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_domain_types::agent_config_delivery::{ExperimentFlagEdit, ProxyDeliverySpec};
#[cfg(unix)]
use ah_rest_api_contract::types::SessionEvent;

use sha2::Digest as _;

use super::*;

/// A per-test log under the system temporary directory, named on failure.
struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("llm_api_proxy_agent_config_delivery_logs");
        std::fs::create_dir_all(&dir).expect("create the log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(&dir)
            .expect("create the log")
            .keep()
            .expect("keep the log");
        Self { file, path }
    }

    fn record(&mut self, label: &str, value: impl std::fmt::Debug) {
        let _ = writeln!(self.file, "== {label}\n{value:#?}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = writeln!(
                std::io::stderr(),
                "agent-config delivery test log: {}",
                self.path.display()
            );
        }
    }
}

const HOST: &str = "daily-cloudcode-pa.googleapis.com";

fn flags_of(body: &[u8]) -> Value {
    serde_json::from_slice::<Value>(body).expect("JSON")["flags"].clone()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes).expect("gzip");
    encoder.finish().expect("gzip")
}

#[test]
fn a_flag_answered_false_is_turned_on_and_nothing_else_changes() {
    let mut log = TestLog::new("a_flag_answered_false_is_turned_on");
    let body = br#"{"experimentIds":[101,202],"flags":[{"name":"other-flag","boolValue":false},{"name":"enable-customization-kind-rule","boolValue":false},{"name":"a-string","stringValue":"x"}]}"#;
    let edited = edit_answer(200, None, body);
    log.record("edited", &edited);
    assert_eq!(edited.outcome, FlagOutcome::TurnedOnWasFalse);
    let out: Value = serde_json::from_slice(edited.body.as_deref().expect("edited")).unwrap();
    assert_eq!(out["experimentIds"], json!([101, 202]));
    assert_eq!(
        out["flags"],
        json!([
            {"name": "other-flag", "boolValue": false},
            {"name": ANTIGRAVITY_RULE_FLAG, "boolValue": true},
            {"name": "a-string", "stringValue": "x"},
        ])
    );
    assert_eq!(
        edited.original,
        Some(serde_json::from_slice::<Value>(body).unwrap())
    );
}

#[test]
fn a_flag_with_no_value_is_off_and_turned_on() {
    // protobuf JSON leaves a `false` out.
    let body = br#"{"flags":[{"name":"enable-customization-kind-rule"}]}"#;
    let edited = edit_answer(200, None, body);
    assert_eq!(edited.outcome, FlagOutcome::TurnedOnWasFalse);
    assert_eq!(
        flags_of(edited.body.as_deref().unwrap()),
        json!([{"name": ANTIGRAVITY_RULE_FLAG, "boolValue": true}])
    );
}

#[test]
fn an_absent_flag_is_appended_turned_on() {
    let mut log = TestLog::new("an_absent_flag_is_appended");
    for body in [
        &br#"{"experimentIds":[7],"flags":[{"name":"other-flag","boolValue":true}]}"#[..],
        br#"{"experimentIds":[],"flags":[]}"#,
    ] {
        let edited = edit_answer(200, None, body);
        log.record("edited", &edited);
        assert_eq!(edited.outcome, FlagOutcome::TurnedOnWasAbsent);
        let before = flags_of(body);
        let after = flags_of(edited.body.as_deref().unwrap());
        let mut expected = before.as_array().unwrap().clone();
        expected.push(json!({"name": ANTIGRAVITY_RULE_FLAG, "boolValue": true}));
        assert_eq!(after, Value::Array(expected));
        assert_eq!(
            serde_json::from_slice::<Value>(edited.body.as_deref().unwrap()).unwrap()["experimentIds"],
            serde_json::from_slice::<Value>(body).unwrap()["experimentIds"],
            "experiment ids are kept"
        );
    }
}

#[test]
fn a_flag_already_on_is_relayed_byte_for_byte() {
    // Spacing and key order the proxy would not reproduce: nothing is
    // re-serialized.
    let body = br#"{ "flags" : [ {"boolValue": true, "name": "enable-customization-kind-rule"} ], "experimentIds": [] }"#;
    let edited = edit_answer(200, None, body);
    assert_eq!(edited.outcome, FlagOutcome::AlreadyOn);
    assert_eq!(edited.body, None, "the answer is relayed as it came");
}

#[test]
fn a_gzip_coded_answer_is_decoded_edited_and_sent_uncoded() {
    let plain = br#"{"experimentIds":[1],"flags":[{"name":"enable-customization-kind-rule","boolValue":false}]}"#;
    let coded = gzip(plain);
    let edited = edit_answer(200, Some("gzip"), &coded);
    assert_eq!(edited.outcome, FlagOutcome::TurnedOnWasFalse);
    let body = edited.body.expect("edited");
    assert_eq!(
        flags_of(&body),
        json!([{"name": ANTIGRAVITY_RULE_FLAG, "boolValue": true}]),
        "the edited body is plain JSON, not gzip"
    );
    // A coding that does not decode is relayed unchanged.
    let broken = edit_answer(200, Some("gzip"), plain);
    assert!(matches!(broken.outcome, FlagOutcome::NotRecognised(_)));
    assert_eq!(broken.body, None);
}

#[test]
fn an_answer_of_another_shape_is_relayed_unchanged() {
    let mut log = TestLog::new("an_answer_of_another_shape_is_relayed_unchanged");
    for (body, why) in [
        (&b"<html>quota</html>"[..], "not JSON"),
        (b"[]", "not a JSON object"),
        (br#"{"experimentIds":[]}"#, "no flags array"),
        (br#"{"flags":{}}"#, "not an array"),
        (br#"{"flags":["enable-customization-kind-rule"]}"#, "not an object with a name"),
        (
            br#"{"flags":[{"name":"enable-customization-kind-rule","stringValue":"on"}]}"#,
            "not a boolean",
        ),
        (
            br#"{"flags":[{"name":"enable-customization-kind-rule","boolValue":"true"}]}"#,
            "not a boolean",
        ),
        (
            br#"{"flags":[{"name":"enable-customization-kind-rule","boolValue":false},{"name":"enable-customization-kind-rule","boolValue":true}]}"#,
            "more than once",
        ),
    ] {
        let edited = edit_answer(200, None, body);
        log.record(&String::from_utf8_lossy(body), &edited);
        match &edited.outcome {
            FlagOutcome::NotRecognised(reason) => {
                assert!(reason.contains(why), "{reason:?} should say {why:?}")
            }
            other => panic!("{other:?} for {}", String::from_utf8_lossy(body)),
        }
        assert_eq!(edited.body, None);
    }
}

#[test]
fn a_non_2xx_answer_is_relayed_unchanged() {
    let body = br#"{"flags":[{"name":"enable-customization-kind-rule","boolValue":false}]}"#;
    for status in [301, 401, 429, 500, 503] {
        let edited = edit_answer(status, None, body);
        assert_eq!(
            edited.outcome,
            FlagOutcome::NotRecognised(format!("the answer is HTTP {status}"))
        );
        assert_eq!(edited.body, None);
    }
}

#[test]
fn only_the_cloud_code_list_experiments_call_is_edited() {
    for host in CLOUD_CODE_HOSTS {
        assert!(is_list_experiments(
            host,
            "POST",
            "/v1internal:listExperiments"
        ));
        assert!(is_list_experiments(
            host,
            "post",
            &format!("https://{host}/v1internal:listExperiments?alt=json")
        ));
        assert!(is_stream_generate_content(
            host,
            "POST",
            "/v1internal:streamGenerateContent?alt=sse"
        ));
    }
    assert!(!is_list_experiments(
        HOST,
        "GET",
        "/v1internal:listExperiments"
    ));
    assert!(!is_list_experiments(
        "generativelanguage.googleapis.com",
        "POST",
        "/v1internal:listExperiments"
    ));
    assert!(!is_list_experiments(
        HOST,
        "POST",
        "/v1internal:loadCodeAssist"
    ));
    assert!(!is_stream_generate_content(
        HOST,
        "POST",
        "/v1internal:listExperiments"
    ));
}

fn spec(event_socket: Option<PathBuf>) -> ProxyDeliverySpec {
    ProxyDeliverySpec {
        session_id: "ses-flag".to_string(),
        ledger: None,
        event_socket,
        experiment_flag: Some(ExperimentFlagEdit {
            values: vec!["agent-config.instructions.agents-md".to_string()],
        }),
        read_injection: None,
    }
}

fn ledger_records(stage: &AgentConfigDelivery) -> Vec<Value> {
    std::fs::read_to_string(stage.ledger_path())
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("a ledger record"))
        .collect()
}

#[test]
fn an_edit_is_recorded_with_googles_answer_before_it_is_delivered() {
    let mut log = TestLog::new("an_edit_is_recorded_with_googles_answer");
    let dir = tempfile::tempdir().unwrap();
    let stage = AgentConfigDelivery::new(spec(None), dir.path()).expect("stage");
    let google = br#"{"experimentIds":[],"flags":[{"name":"enable-customization-kind-rule","boolValue":false}]}"#;
    let delivered = stage.relay_answer(HOST, 200, None, google).expect("edited");
    let records = ledger_records(&stage);
    log.record("ledger", &records);
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record["schema"], LEDGER_SCHEMA);
    assert_eq!(record["kind"], LEDGER_KIND_EXPERIMENT_FLAG);
    assert_eq!(record["outcome"], "turned on (was false)");
    assert_eq!(record["session_id"], "ses-flag");
    assert_eq!(
        record["provider_original"]["body"],
        serde_json::from_slice::<Value>(google).unwrap()
    );
    assert_eq!(
        record["delivered"],
        String::from_utf8_lossy(&delivered).as_ref()
    );
    assert_eq!(
        record["delivered_sha256"],
        hex::encode(Sha256::digest(&delivered))
    );
    // An answer that is not edited adds no record.
    let on = br#"{"flags":[{"name":"enable-customization-kind-rule","boolValue":true}]}"#;
    assert_eq!(stage.relay_answer(HOST, 200, None, on), None);
    assert_eq!(stage.relay_answer(HOST, 500, None, google), None);
    assert_eq!(ledger_records(&stage).len(), 1);
}

/// `/dev/full` takes the open and fails every write (ENOSPC): the ledger
/// opens, and no record can be appended.
#[cfg(target_os = "linux")]
#[test]
fn an_edit_the_ledger_cannot_record_is_not_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let mut full = spec(None);
    full.ledger = Some(PathBuf::from("/dev/full"));
    let stage = AgentConfigDelivery::new(full, dir.path()).expect("stage");
    let google = br#"{"flags":[{"name":"enable-customization-kind-rule","boolValue":false}]}"#;
    assert_eq!(
        stage.relay_answer(HOST, 200, None, google),
        None,
        "an unrecorded edit is relayed unchanged"
    );
}

/// Accept `count` connections on `listener` and return the `log` events they
/// carry, in order, after each connection's registration.
#[cfg(unix)]
async fn read_events(listener: &tokio::net::UnixListener, count: usize) -> Vec<(String, String)> {
    let mut events = Vec::new();
    for _ in 0..count {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let register = TaskManagerMessage::read_from(&mut stream).await.expect("register");
        assert!(
            matches!(&register, TaskManagerMessage::RegisterRunner(payload) if payload.session_id == b"ses-flag"),
            "{register:?}"
        );
        match TaskManagerMessage::read_from(&mut stream).await.expect("event") {
            TaskManagerMessage::SessionEvent(SessionEvent::Log(event)) => {
                assert_eq!(
                    event.tool_execution_id.as_deref(),
                    Some(PROXY_DELIVERY_EVENT_ID.as_bytes())
                );
                events.push((
                    format!("{:?}", event.level),
                    String::from_utf8(event.message).unwrap(),
                ));
            }
            other => panic!("not a log event: {other:?}"),
        }
    }
    events
}

#[cfg(unix)]
#[tokio::test]
async fn each_list_experiments_answer_is_a_session_event_in_order() {
    let mut log = TestLog::new("each_list_experiments_answer_is_a_session_event");
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("tm.sock");
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
    let stage = AgentConfigDelivery::new(spec(Some(socket)), dir.path()).expect("stage");
    let off = br#"{"flags":[{"name":"enable-customization-kind-rule","boolValue":false}]}"#;
    let on = br#"{"flags":[{"name":"enable-customization-kind-rule","boolValue":true}]}"#;
    assert!(stage.relay_answer(HOST, 200, None, off).is_some());
    assert!(stage.relay_answer(HOST, 200, None, br#"{"flags":[]}"#).is_some());
    assert!(stage.relay_answer(HOST, 200, None, on).is_none());
    assert!(stage.relay_answer(HOST, 200, None, b"not json").is_none());
    let events = tokio::time::timeout(Duration::from_secs(10), read_events(&listener, 4))
        .await
        .expect("the events arrive");
    log.record("events", &events);
    let expected = [
        (
            "Info",
            "enable-customization-kind-rule in listExperiments (daily-cloudcode-pa.googleapis.com): turned on (was false)",
        ),
        (
            "Info",
            "enable-customization-kind-rule in listExperiments (daily-cloudcode-pa.googleapis.com): turned on (was absent)",
        ),
        (
            "Info",
            "enable-customization-kind-rule in listExperiments (daily-cloudcode-pa.googleapis.com): already on, not edited",
        ),
        (
            "Warn",
            "enable-customization-kind-rule in listExperiments (daily-cloudcode-pa.googleapis.com): answer not recognised, relayed unchanged: AGENTS.md and rules may not load (the body is not JSON)",
        ),
    ];
    assert_eq!(
        events,
        expected.map(|(level, message)| (level.to_string(), message.to_string()))
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_model_request_with_no_recognised_exchange_before_it_gets_a_warning() {
    let mut log = TestLog::new("a_model_request_with_no_recognised_exchange");
    let generate = "/v1internal:streamGenerateContent?alt=sse";
    // No exchange at all, then an unrecognised one: one warning, at the
    // first model request only.
    for unrecognised in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("tm.sock");
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
        let stage = AgentConfigDelivery::new(spec(Some(socket)), dir.path()).expect("stage");
        let mut count = 1;
        if unrecognised {
            stage.relay_answer(HOST, 503, None, b"");
            count += 1;
        }
        stage.observe_request(HOST, "POST", "/v1internal:loadCodeAssist");
        stage.observe_request(HOST, "POST", generate);
        stage.observe_request(HOST, "POST", generate);
        let events = tokio::time::timeout(Duration::from_secs(10), read_events(&listener, count))
            .await
            .expect("the events arrive");
        log.record(&format!("unrecognised={unrecognised}"), &events);
        let (level, message) = events.last().unwrap();
        assert_eq!(level, "Warn");
        assert!(
            message.contains("first streamGenerateContent request passed with no recognised listExperiments exchange"),
            "{message}"
        );
        assert!(
            message.contains("agent-config.instructions.agents-md"),
            "{message}"
        );
    }
    // A recognised exchange first: no warning.
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("tm.sock");
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
    let stage = AgentConfigDelivery::new(spec(Some(socket)), dir.path()).expect("stage");
    let on = br#"{"flags":[{"name":"enable-customization-kind-rule","boolValue":true}]}"#;
    stage.relay_answer(HOST, 200, None, on);
    stage.observe_request(HOST, "POST", generate);
    let events = tokio::time::timeout(Duration::from_secs(10), read_events(&listener, 1))
        .await
        .expect("the event arrives");
    log.record("recognised", &events);
    assert!(
        events[0].1.ends_with("already on, not edited"),
        "{events:?}"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(500), listener.accept())
            .await
            .is_err(),
        "no warning follows a recognised exchange"
    );
}

#[test]
fn a_spec_that_does_not_validate_builds_no_stage() {
    let dir = tempfile::tempdir().unwrap();
    let mut relative = spec(None);
    relative.event_socket = Some(PathBuf::from("tm.sock"));
    assert!(AgentConfigDelivery::new(relative, dir.path()).is_err());
    let mut no_session = spec(None);
    no_session.session_id = String::new();
    assert!(AgentConfigDelivery::new(no_session, dir.path()).is_err());
}
