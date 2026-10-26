// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The synthetic archived session the Fleet-Session-Archive FSA7 suites
//! resume (`session_resume_archived.rs`, `archived_resume_on_executor.rs`),
//! and the stand-ins they run the real agents against.
//!
//! * A synthetic Claude Code transcript with a marker in each part of its
//!   history (first user turn, thinking, tool output, closing text). No real
//!   transcript content.
//! * Its registration on a server and the upload of its AHR, as an executor's
//!   `ah session import` does (FSA4).
//! * The scenario mock LLM: a loopback `llm-api-proxy test-server` answering
//!   every request with one fixed line and logging the request bodies. It
//!   stands in for the Anthropic and OpenAI APIs, which a test must not call
//!   (cost, credentials, nondeterminism); what is judged is the request the
//!   real agent builds from the resumed session, which the mock records
//!   unchanged.
//! * A proxy that refuses every request, so a real agent that tries a host
//!   other than the loopback mock fails visibly instead of leaving the
//!   machine.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const NATIVE_SESSION: &str = "11111111-2222-4333-8444-555555555555";
pub const FIRST_MARKER: &str = "FSA7-FIRST-USER-7c1d";
pub const TOOL_MARKER: &str = "FSA7-TOOL-OUTPUT-2b9e";
pub const LAST_MARKER: &str = "FSA7-LAST-ASSISTANT-5f0a";
pub const THINKING_MARKER: &str = "FSA7-THINKING-0d3c";
pub const MOCK_REPLY: &str = "MIGRATED-SESSION-MOCK-REPLY";
pub const REQUIRE_REAL_CLAUDE_ENV: &str = "AH_TEST_REQUIRE_REAL_CLAUDE";
pub const REQUIRE_REAL_CODEX_ENV: &str = "AH_TEST_REQUIRE_REAL_CODEX";

/// A Claude Code transcript recorded in `cwd`: a user turn, an assistant turn
/// with thinking, text and a tool call, the call's result, and a closing
/// assistant text. Synthetic: no real transcript content.
pub fn write_claude_fixture(dir: &Path, cwd: &Path) -> PathBuf {
    let record = |fields: Value| {
        let mut record = json!({
            "parentUuid": null, "isSidechain": false, "userType": "external",
            "cwd": cwd, "sessionId": NATIVE_SESSION, "version": "2.1.300",
            "gitBranch": "main",
        });
        for (key, value) in fields.as_object().expect("object") {
            record[key] = value.clone();
        }
        record.to_string()
    };
    let lines = [
        record(json!({
            "type": "user", "uuid": "u1", "timestamp": "2026-01-02T03:04:05.000Z",
            "message": {"role": "user", "content": format!("{FIRST_MARKER} list the files")},
        })),
        record(json!({
            "type": "assistant", "uuid": "a1", "parentUuid": "u1",
            "timestamp": "2026-01-02T03:04:06.000Z",
            "message": {"role": "assistant", "model": "claude-synthetic-1", "content": [
                {"type": "thinking", "thinking": THINKING_MARKER, "signature": "sig"},
                {"type": "text", "text": "Listing them."},
                {"type": "tool_use", "id": "toolu_fsa7", "name": "Bash", "input": {"command": "ls"}},
            ]},
        })),
        record(json!({
            "type": "user", "uuid": "u2", "parentUuid": "a1",
            "timestamp": "2026-01-02T03:04:07.000Z",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_fsa7",
                 "content": [{"type": "text", "text": TOOL_MARKER}], "is_error": false},
            ]},
        })),
        record(json!({
            "type": "assistant", "uuid": "a2", "parentUuid": "u2",
            "timestamp": "2026-01-02T03:04:08.000Z",
            "message": {"role": "assistant", "model": "claude-synthetic-1",
                        "content": [{"type": "text", "text": format!("{LAST_MARKER} done.")}]},
        })),
    ];
    let path = dir.join(format!("{NATIVE_SESSION}.jsonl"));
    std::fs::create_dir_all(dir).expect("fixture dir");
    std::fs::write(&path, lines.join("\n") + "\n").expect("write fixture");
    path
}

/// Register the imported fixture on the server at `base_url` (authenticated
/// with the `Authorization` header value `authorization`) and upload its
/// frames, as `ah session import --upload` does; returns the server session
/// id.
pub async fn upload_imported(
    base_url: &str,
    authorization: &str,
    native: &Path,
    ahr: &Path,
    import: &Value,
) -> String {
    let authed = |request: reqwest::RequestBuilder| request.header("Authorization", authorization);
    let client = reqwest::Client::new();
    let bytes = std::fs::read(native).expect("read native");
    let provenance = &import["provenance"];
    let registration = json!({
        "agent": "claude-code",
        "native_session_id": provenance["native_session_id"],
        "device_id": ah_device_id::DeviceId::random().as_str(),
        "origin_host": "fsa7-test-host",
        "cwd": provenance["cwd"],
        "agent_version": provenance["agent_version"],
        "converter_version": provenance["converter_version"],
        "native_len": bytes.len(),
        "native_sha256": hex::encode(Sha256::digest(&bytes)),
        "prefix_stable": true,
    });
    let response = authed(client.post(format!("{}/api/v1/sessions/import", base_url)))
        .json(&registration)
        .send()
        .await
        .expect("register");
    assert!(
        response.status().is_success(),
        "register: {:?}",
        response.text().await
    );
    let registered: Value = response.json().await.expect("registration JSON");
    let session_id = registered["session_id"].as_str().expect("session_id").to_string();
    // An imported session's uploads name the recording generation its
    // registration returned (FSA4's fence against a superseded upload).
    let generation = registered["recording_generation"]
        .as_u64()
        .expect("recording_generation")
        .to_string();

    let records = ah_recorder::AhrReader::new(ahr)
        .expect("open AHR")
        .read_all_records()
        .expect("read records");
    let mut body = Vec::new();
    for record in &records {
        let mut bytes = Vec::new();
        record.write_to(&mut bytes).expect("encode record");
        body.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        body.extend_from_slice(&bytes);
    }
    let response = authed(client.post(format!(
        "{}/api/v1/sessions/{session_id}/recording/append",
        base_url
    )))
    .header("Content-Type", "application/vnd.ah.ahr-frames")
    .header("X-AH-Last-Event-Seq", records.len().to_string())
    .header("X-AH-Frame-Count", records.len().to_string())
    .header(
        ah_rest_api_contract::RECORDING_GENERATION_HEADER,
        &generation,
    )
    .body(body)
    .send()
    .await
    .expect("append");
    assert!(
        response.status().is_success(),
        "append: {:?}",
        response.text().await
    );
    let response = authed(client.post(format!(
        "{}/api/v1/sessions/{session_id}/recording/finalize",
        base_url
    )))
    .header(
        ah_rest_api_contract::RECORDING_GENERATION_HEADER,
        &generation,
    )
    .json(&json!({"final_event_seq": records.len()}))
    .send()
    .await
    .expect("finalize");
    assert!(
        response.status().is_success(),
        "finalize: {:?}",
        response.text().await
    );
    session_id
}

pub struct ScenarioMockLlm {
    child: std::process::Child,
    pub url: String,
    request_log: PathBuf,
}

impl ScenarioMockLlm {
    pub fn start(dir: &Path, agent_type: &str) -> Self {
        let scenario = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/scenarios/session/migrated_session_resume_probe.yaml");
        assert!(scenario.is_file(), "scenario {} exists", scenario.display());
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("free port")
            .port();
        let request_log = dir.join(format!("mock-llm-{agent_type}-requests.json"));
        let child = Command::new(ah_agents::test_utils::llm_api_proxy_bin())
            .args([
                "test-server",
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .arg("--scenario-file")
            .arg(&scenario)
            .args(["--agent-type", agent_type, "--log-body", "--request-log"])
            .arg(&request_log)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start llm-api-proxy test-server");
        let mock = Self {
            child,
            url: format!("http://127.0.0.1:{port}"),
            request_log,
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while ureq::get(&format!("{}/health", mock.url)).call().is_err() {
            assert!(std::time::Instant::now() < deadline, "mock LLM not healthy");
            std::thread::sleep(Duration::from_millis(100));
        }
        mock
    }

    /// Every logged request body.
    pub fn bodies(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(&self.request_log).unwrap_or_default();
        serde_json::Deserializer::from_str(&text)
            .into_iter::<Value>()
            .map_while(Result::ok)
            .map(|entry| entry["body"].clone())
            .filter(|body| !body.is_null())
            .collect()
    }
}

impl Drop for ScenarioMockLlm {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A proxy that refuses everything and counts what reached it.
pub struct BlockingProxy {
    pub url: String,
    attempts: Arc<std::sync::Mutex<Vec<String>>>,
}

impl BlockingProxy {
    pub fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind proxy");
        let url = format!("http://{}", listener.local_addr().expect("proxy addr"));
        let attempts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = attempts.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                use std::io::{Read, Write};
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut head = [0u8; 256];
                let read = stream.read(&mut head).unwrap_or(0);
                let line = String::from_utf8_lossy(&head[..read])
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                recorded.lock().expect("proxy log").push(line);
                let _ = stream.write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        Self { url, attempts }
    }

    pub fn attempts(&self) -> Vec<String> {
        self.attempts.lock().expect("proxy log").clone()
    }

    pub fn env(&self) -> Vec<(&'static str, String)> {
        let mut env = vec![
            ("NO_PROXY", "127.0.0.1,localhost".to_string()),
            ("no_proxy", "127.0.0.1,localhost".to_string()),
        ];
        for name in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            env.push((name, self.url.clone()));
        }
        env
    }
}

pub fn strings_in(value: &Value) -> Vec<&str> {
    match value {
        Value::String(text) => vec![text.as_str()],
        Value::Array(items) => items.iter().flat_map(strings_in).collect(),
        Value::Object(map) => map.values().flat_map(strings_in).collect(),
        _ => Vec::new(),
    }
}

/// The real binary named `name`, or a visible skip.
pub fn real_binary_or_skip(name: &str, require_env: &str, test: &str) -> Option<PathBuf> {
    if name == "claude" {
        if let Some(obstacle) = ah_agents::claude_code::session_verify::managed_settings_obstacle()
        {
            return skip(
                test,
                require_env,
                &format!(
                    "{obstacle}, which could route the real `claude` away from the local mock"
                ),
            );
        }
    }
    match which::which(name) {
        Ok(path) => Some(path),
        Err(_) => skip(
            test,
            require_env,
            &format!("the real `{name}` is not on PATH; this test runs it against a local mock"),
        ),
    }
}

pub fn skip(test: &str, require_env: &str, why: &str) -> Option<PathBuf> {
    let reason = format!("SKIPPED {test}: {why}. Set {require_env}=1 to make this a failure.");
    assert!(std::env::var(require_env).as_deref() != Ok("1"), "{reason}");
    let _ = std::io::Write::write_all(
        &mut std::io::stderr().lock(),
        format!("{reason}\n").as_bytes(),
    );
    ci_skip_tracker::record_skipped_test(test, &reason);
    None
}

/// The agent events of an AHR recording, as `(event kind tag, payload)`.
pub fn agent_events_of(ahr_bytes: &[u8]) -> Vec<(u8, Value)> {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("recording.ahr");
    std::fs::write(&path, ahr_bytes).expect("write recording");
    ah_recorder::AhrReader::new(&path)
        .expect("open recording")
        .read_all_records()
        .expect("read recording")
        .into_iter()
        .filter_map(|record| match record {
            ah_recorder::Record::AgentEvent(event) => Some((
                event.event_kind_tag,
                serde_json::from_slice(&event.payload).unwrap_or(Value::Null),
            )),
            _ => None,
        })
        .collect()
}

/// A continuation's recording holds the resumed turn as conversation events
/// — the new user message and the agent's reply as a `Thought` — and none of
/// the history the native session was installed with.
pub fn assert_holds_the_resumed_turn(events: &[(u8, Value)], probe: &str) {
    use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_USER_MESSAGE};
    let carries = |payload: &Value, needle: &str| {
        strings_in(payload).iter().any(|text| text.contains(needle))
    };
    assert!(
        events
            .iter()
            .any(|(tag, payload)| *tag == EVENT_TAG_USER_MESSAGE && carries(payload, probe)),
        "the new user turn is a conversation event: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|(tag, payload)| *tag == EVENT_TAG_AGENT_MESSAGE && carries(payload, MOCK_REPLY)),
        "the agent's reply is a conversation event: {events:?}"
    );
    for marker in [FIRST_MARKER, TOOL_MARKER, LAST_MARKER, THINKING_MARKER] {
        assert!(
            !events.iter().any(|(_, payload)| carries(payload, marker)),
            "the installed history ({marker}) is not recorded again: {events:?}"
        );
    }
}
