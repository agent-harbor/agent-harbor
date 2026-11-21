// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session traffic --ahr <recording>` (`specs/LLM-Traffic-Visualizer.md`
//! § "Terminal UI and command"): the list and the exports read straight from a
//! recording, with no server.
//!
//! The recording is a real AHR file written with the recorder's own writer,
//! holding the session events a recorder writes for captured traffic
//! (`LlmTraffic` chunks and the linked `LlmRequest`). Its bodies are mock-LLM
//! traffic written here. No mock objects. The "secret" is a fabricated string
//! in a format the redaction detectors recognise, planted to prove the
//! command never prints it.

use ah_process_output::ReliableOutput;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use ah_recorder::format::{RecAgentEvent, Record, session_event_kind_tag};
use ah_recorder::writer::{AhrWriter, WriterConfig, now_ns};
use ah_rest_api_contract::{
    LlmTrafficHead, SessionEvent, SessionLlmRequestCapture, SessionLlmRequestEvent,
    SessionLlmTrafficEvent,
};

const FAKE_ANTHROPIC_KEY: &str = "sk-ant-api03-Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As";

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-session-traffic-cli-{name}-{}.log",
            std::process::id()
        ));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn exchange_events(id: &str, started_ms: u64, user: &str, answer: &str) -> Vec<SessionEvent> {
    let head = LlmTrafficHead {
        transport: "http".to_string(),
        method: "POST".to_string(),
        host: "api.anthropic.com".to_string(),
        path: "/v1/messages".to_string(),
        inference: true,
        headers: vec![("content-type".to_string(), "application/json".to_string())],
        started_at_ms: Some(started_ms),
        responded_at_ms: Some(started_ms + 20),
        ended_at_ms: Some(started_ms + 250),
        ..LlmTrafficHead::default()
    };
    let request = serde_json::json!({
        "model": "claude-sonnet-x", "max_tokens": 32, "stream": true,
        "system": "You are the agent.",
        "messages": [{"role": "user", "content": user}],
    });
    let response = [
        serde_json::json!({"type":"message_start","message":{"id":format!("msg_{id}"),"usage":{"input_tokens":7}}}),
        serde_json::json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":answer}}),
        serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}),
    ]
    .iter()
    .map(|event| format!("data: {event}\n\n"))
    .collect::<String>();
    let chunk = |part: &str, head: &LlmTrafficHead, body: String| {
        SessionEvent::LlmTraffic(SessionLlmTrafficEvent {
            exchange_id: id.as_bytes().to_vec(),
            part: part.as_bytes().to_vec(),
            chunk_index: 0,
            chunk_count: 1,
            head: serde_json::to_vec(head).expect("head"),
            body: body.into_bytes(),
            timestamp: started_ms / 1000,
        })
    };
    vec![
        chunk("request", &head, request.to_string()),
        chunk(
            "response",
            &LlmTrafficHead {
                status: Some(200),
                ..head.clone()
            },
            response,
        ),
        SessionEvent::LlmRequest(SessionLlmRequestEvent {
            model: b"claude-sonnet-x".to_vec(),
            message_count: 1,
            response_summary: Vec::new(),
            has_tool_calls: false,
            usage: None,
            serving_credential_account: None,
            is_session_tied: true,
            timestamp: started_ms / 1000,
            capture: Some(Arc::new(SessionLlmRequestCapture {
                exchange_id: Some(id.as_bytes().to_vec()),
                ..SessionLlmRequestCapture::default()
            })),
        }),
    ]
}

fn write_recording(path: &Path, events: &[SessionEvent]) {
    let config = WriterConfig::default().with_max_block_size(1024 * 1024).with_brotli_quality(0);
    let mut writer = AhrWriter::create(path, config).expect("create the recording");
    let ts = now_ns();
    for (index, event) in events.iter().enumerate() {
        let payload = serde_json::to_vec(event).expect("event JSON");
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                ts + index as u64,
                index as u32,
                session_event_kind_tag(event),
                payload,
            )))
            .expect("write the event");
    }
    writer.finalize().expect("finalize the recording");
}

/// `ah session traffic --ahr <recording> [extra]` confined to `home`.
fn traffic(home: &Path, recording: &Path, extra: &[&str], log: &mut TestLog) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["session", "traffic", "--ahr"])
        .arg(recording)
        .args(extra)
        .env("HOME", home)
        .env("AH_HOME", home.join("ah"))
        .env("AH_LOG_FILE", home.join("ah.log"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("TZ", "UTC")
        .env_remove("AH_INSTANCE_NAME")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .reliable_output()
        .expect("run ah session traffic");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    log.record(format!(
        "args {extra:?}\nstatus {}\nstdout:\n{stdout}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    ));
    assert!(
        output.status.success(),
        "ah session traffic {extra:?} failed; see the log"
    );
    stdout
}

/// The list, as JSON and as text, and both exports, read from a recording;
/// none prints the planted credential.
///
/// @tag llm-traffic
/// @tag cli
/// @spec specs/LLM-Traffic-Visualizer.md#terminal-ui-and-command
#[test]
fn llm_traffic_cli_lists_and_exports_a_recording() {
    let mut log = TestLog::new("list-export");
    let home = tempfile::tempdir().expect("home");
    let recording = home.path().join("session-abc.ahr");
    let t0 = 1_762_246_800_000;
    let mut events = exchange_events(
        "x-1",
        t0,
        &format!("my key {FAKE_ANTHROPIC_KEY}"),
        "First answer",
    );
    events.extend(exchange_events(
        "x-2",
        t0 + 1_000,
        "and then?",
        "Second answer",
    ));
    write_recording(&recording, &events);

    let json = traffic(home.path(), &recording, &["--json", "--list"], &mut log);
    let list: serde_json::Value = serde_json::from_str(&json).expect("list JSON");
    assert_eq!(
        list["sessionId"], "session-abc",
        "named after the recording"
    );
    assert_eq!(list["captured"], true);
    let ids: Vec<&str> = list["exchanges"]
        .as_array()
        .expect("exchanges")
        .iter()
        .filter_map(|e| e["id"].as_str())
        .collect();
    assert_eq!(ids, ["x-1", "x-2"]);
    assert_eq!(list["exchanges"][1]["preview"], "Second answer");

    let text = traffic(home.path(), &recording, &["--list"], &mut log);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[0].starts_with("09:00:00.000 main"), "{text}");
    assert!(lines[0].ends_with("[x-1]"), "{text}");

    let searched = traffic(
        home.path(),
        &recording,
        &["--json", "--list", "--query", "SECOND"],
        &mut log,
    );
    let searched: serde_json::Value = serde_json::from_str(&searched).expect("searched JSON");
    assert_eq!(searched["exchanges"].as_array().map(Vec::len), Some(1));

    let har = traffic(home.path(), &recording, &["--export", "har"], &mut log);
    let har: serde_json::Value = serde_json::from_str(&har).expect("HAR JSON");
    assert_eq!(har["log"]["version"], "1.2");
    assert_eq!(har["log"]["entries"][0]["time"], 250);

    let jsonl = traffic(home.path(), &recording, &["--export", "jsonl"], &mut log);
    assert_eq!(jsonl.lines().count(), 2);

    // The recorded WebUI fixtures' details: the assembler's parsed
    // conversation and response, and the second turn's prompt delta.
    let details = traffic(
        home.path(),
        &recording,
        &["--json", "--list", "--details"],
        &mut log,
    );
    let parsed: serde_json::Value = serde_json::from_str(&details).expect("details JSON");
    let details_list = parsed.as_array().expect("an array of details");
    assert_eq!(details_list.len(), 2);
    assert_eq!(details_list[1]["summary"]["id"], "x-2");
    assert!(
        details_list[1]["conversation"]["messages"].is_array(),
        "{details}"
    );
    assert!(
        details_list[1]["responseContent"]["blocks"].is_array(),
        "{details}"
    );

    for output in [&json, &text, &jsonl, &har.to_string(), &details] {
        assert!(
            !output.contains(FAKE_ANTHROPIC_KEY),
            "the planted key was printed: {output}"
        );
    }
    assert!(jsonl.contains("[REDACTED"), "the redaction is visible");
}
