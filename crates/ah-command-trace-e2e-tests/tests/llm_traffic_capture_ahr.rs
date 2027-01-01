// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The full LLM traffic of a session in its AHR file (HD-AREQ5), end to end:
//! the capture tests of `specs/Halt-Discovery.md` § "Testing".
//!
//! - **Bodies round-trip through the AHR file**: the real Codex CLI, recorded
//!   by `ah agent record`, makes one turn through each proxy path and each
//!   Codex transport (the forwarding proxy and the MITM, each over HTTP and
//!   over the Responses WebSocket) with
//!   `--record-llm-traffic-in-ahr`; the request the mock received and the
//!   response it sent come back out of the AHR file through the AHR tooling
//!   (`ah agent replay --print-llm-traffic`), linked to the `LlmRequest`.
//! - **Secrets are absent**: credentials planted in the request (the API key
//!   Codex sends as its `Authorization: Bearer` header, and an Anthropic key,
//!   an AWS key, a GitHub token, a PEM private key, a `password =` assignment
//!   and a bearer token in the instructions Codex sends) reach the mock — the
//!   positive control — and are in no record of the AHR file (decompressed)
//!   and in no log or artifact the proxy or the recorder wrote.
//! - **The size cap records its notice**, on every path and transport.
//! - **A third-party-grant session is refused** with
//!   `ahr_raw_body_capture_forbidden`, before the agent runs.
//!
//! ## Mocks, justified
//!
//! The LLM is the scenario mock (`llm-api-proxy test-server`): a test cannot
//! spend a live provider's budget, and the mock's request log is the
//! independent record of what the proxy forwarded. Codex, both proxy paths,
//! the recorder, the AHR file and the replay tooling are the production code.

#![cfg(unix)]

#[path = "support/capture_ahr.rs"]
mod capture_ahr;
use capture_ahr::*;
#[path = "support/codex_proxy_record.rs"]
mod codex_proxy_record;
use codex_proxy_record::*;

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use ah_recorder::format::Record;
use ah_recorder::llm_traffic::{LlmTrafficReport, assemble_llm_traffic};
use ah_recorder::{AhrEvent, AhrReader};
use ah_rest_api_contract::types::SessionEvent;
use tokio::process::Command;

/// The key Codex sends on the plain runs; the rewriting proxy routes on it.
const SESSION_KEY: &str = "test-key-main_agent";

fn pong_scenario() -> String {
    "name: \"llm-traffic\"\ntimeline:\n  - llmResponse:\n      - assistant:\n          - [0, \"pong\"]\n"
        .to_string()
}

fn capture_flags() -> Vec<String> {
    vec!["--record-llm-traffic-in-ahr".to_string()]
}

/// `ah agent replay --print-llm-traffic [--json]` on `ahr`: the AHR tooling
/// the investigator uses, run as a separate process.
async fn replay_llm_traffic(ahr: &Path, json: bool) -> String {
    let mut cmd = Command::new(ah_path());
    clear_enclosing_session_env(&mut cmd);
    cmd.args(["agent", "replay", "--print-llm-traffic"]);
    if json {
        cmd.arg("--json");
    }
    let output = tokio::time::timeout(Duration::from_secs(60), cmd.arg(ahr).output())
        .await
        .expect("ah agent replay timed out")
        .expect("run ah agent replay");
    assert!(
        output.status.success(),
        "ah agent replay --print-llm-traffic failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("replay output is UTF-8")
}

/// The parsed JSON report of the replay tooling.
async fn replayed_report(ahr: &Path) -> serde_json::Value {
    let text = replay_llm_traffic(ahr, true).await;
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("replay JSON: {error}: {text}"))
}

/// The inference exchanges of a replayed report.
fn inference_exchanges(report: &serde_json::Value) -> Vec<&serde_json::Value> {
    report["exchanges"]
        .as_array()
        .map(|exchanges| {
            exchanges
                .iter()
                .filter(|exchange| exchange["request"]["head"]["inference"] == true)
                .collect()
        })
        .unwrap_or_default()
}

/// `value` with every string redacted as the capture redacts text.
fn redacted_json(value: &serde_json::Value) -> serde_json::Value {
    let redactor = ah_credentials::traffic_redaction::TrafficRedactor::new();
    fn walk(
        value: &serde_json::Value,
        redactor: &ah_credentials::traffic_redaction::TrafficRedactor,
    ) -> serde_json::Value {
        match value {
            serde_json::Value::String(text) => {
                serde_json::Value::String(redactor.redact_text(text).text)
            }
            serde_json::Value::Array(items) => {
                items.iter().map(|item| walk(item, redactor)).collect()
            }
            serde_json::Value::Object(map) => {
                map.iter().map(|(key, item)| (key.clone(), walk(item, redactor))).collect()
            }
            other => other.clone(),
        }
    }
    walk(value, &redactor)
}

/// The `/responses` request bodies the mock received.
fn upstream_response_bodies(request_log: &Path) -> Vec<serde_json::Value> {
    upstream_requests(request_log)
        .into_iter()
        .filter(|entry| {
            entry["type"] == "request"
                && entry["path"].as_str().is_some_and(|path| path.ends_with("/responses"))
        })
        .map(|entry| entry["body"].clone())
        .collect()
}

async fn assert_bodies_round_trip(path: ProxyPath) {
    let run = record_codex_through_proxy(CodexRecordRun {
        path,
        name: "hd-traffic-roundtrip".to_string(),
        scenario_yaml: pong_scenario(),
        proxy_args: capture_flags(),
        prompt: "say pong".to_string(),
        api_key: SESSION_KEY.to_string(),
        work_files: Vec::new(),
    })
    .await;
    let context = &run.context;
    assert!(
        run.output.status.success(),
        "the recorded Codex turn did not complete; {context}"
    );

    // Read back through the AHR tooling, as a separate process.
    let report = replayed_report(&run.ahr).await;
    let exchanges = inference_exchanges(&report);
    let upstream = upstream_response_bodies(&run.request_log);
    assert!(
        !upstream.is_empty(),
        "control: the mock answered a /responses request; {context}"
    );
    // Every inference request the mock answered is in the AHR file.
    let generating: Vec<&&serde_json::Value> = exchanges
        .iter()
        .filter(|exchange| {
            exchange["response"]["body"].as_str().is_some_and(|body| body.contains("pong"))
        })
        .collect();
    assert_eq!(
        generating.len(),
        1,
        "exactly one captured exchange carries the turn's answer: {report:#}; {context}"
    );
    let exchange = generating[0];

    // REQUEST: the body Codex sent is the body the mock received, redacted. The
    // mock logs the JSON it was handed (a WebSocket `response.create`
    // unwrapped), so the two are compared on what both carry: the model and
    // the input items, the mock's after the same redaction the capture applies
    // (it replaces, for one, the high-entropy message ids).
    let captured_request: serde_json::Value =
        serde_json::from_str(exchange["request"]["body"].as_str().expect("request body"))
            .unwrap_or_else(|error| panic!("the captured request is the JSON Codex sent: {error}"));
    let received = upstream
        .iter()
        .find(|body| redacted_json(&body["input"]) == captured_request["input"])
        .unwrap_or_else(|| {
            panic!(
                "no request the mock received has the captured input {:#}; {context}",
                captured_request["input"]
            )
        });
    assert_eq!(received["model"], captured_request["model"], "{context}");
    assert!(
        serde_json::to_string(&captured_request["input"])
            .expect("input")
            .contains("say pong"),
        "the captured request holds the prompt; {context}"
    );
    assert_eq!(
        exchange["request"]["missingChunks"],
        serde_json::json!([]),
        "{context}"
    );

    // RESPONSE: the event sequence the mock streamed, whole, ending the turn.
    let response = exchange["response"]["body"].as_str().expect("response body");
    assert!(
        response.contains("response.completed"),
        "the stored response is the event sequence up to its terminal event: {response}; {context}"
    );
    assert!(
        exchange["response"]["head"]["incomplete"].is_null(),
        "a completed turn is not marked incomplete; {context}"
    );

    // The response carries no credential, so nothing in it is redacted: the
    // ids a reader follows a conversation by (`resp_…`, `msg_…`) are intact.
    assert!(
        !response.contains("[REDACTED"),
        "nothing in the mock's answer is a credential: {response}; {context}"
    );
    assert_eq!(
        exchange["response"]["head"]["transport"],
        if matches!(
            path,
            ProxyPath::RewritingWebSocket | ProxyPath::MitmWebSocket
        ) {
            "websocket"
        } else {
            "http"
        },
        "the turn went over the transport under test; {context}"
    );

    // LINK: on every path the exchange is linked to the turn's `LlmRequest`.
    // The MITM emits that call itself; the forwarding proxy, which emits none
    // for the Responses API, has the captured exchange emit it.
    let events = session_events_from_ahr(&run.ahr);
    let llm_requests = llm_request_events(&events);
    let linked: Vec<_> = llm_requests
        .iter()
        .filter_map(|request| request.capture.as_ref()?.exchange_id.clone())
        .map(|id| String::from_utf8_lossy(&id).into_owned())
        .collect();
    assert!(
        linked.iter().any(|id| exchange["exchangeId"] == id.as_str()),
        "the turn's LlmRequest names exchange {}: linked ids {linked:?}; {context}",
        exchange["exchangeId"]
    );
    assert!(
        exchange["llmRequest"].is_object(),
        "the tooling joins the exchange to its LlmRequest; {context}"
    );
    assert_eq!(
        exchange["llmRequest"]["model"], captured_request["model"],
        "the linked LlmRequest is this call's; {context}"
    );
    for inference in &exchanges {
        assert!(
            inference["llmRequest"].is_object(),
            "every captured inference exchange is linked: {inference:#}; {context}"
        );
    }

    // The text rendering a person reads shows the same exchange.
    let text = replay_llm_traffic(&run.ahr, false).await;
    assert!(
        text.contains("pong") && text.contains("say pong"),
        "the text rendering shows both bodies; {context}"
    );
    run.cleanup();
}

// ---------------------------------------------------------------------------
// Secrets are absent
// ---------------------------------------------------------------------------

/// The key Codex sends, and so its `Authorization: Bearer` header value.
const OPENAI_KEY_SENTINEL: &str = "sk-proj-HDtrafficSentinel7Qx2Lm9Rt4Vw6Yz1Ac5De";

/// Credential material planted in the instructions Codex sends to the model,
/// one per secret class, by the value that must not reach the AHR file.
fn planted_secrets() -> Vec<(&'static str, &'static str, String)> {
    vec![
        (
            "anthropic api key",
            "sk-ant-api03-HDsentinel9Xr4Tn8Vb6Wc1Yd3Fg5Hj0Ask",
            "Anthropic key: sk-ant-api03-HDsentinel9Xr4Tn8Vb6Wc1Yd3Fg5Hj0Ask".to_string(),
        ),
        (
            "aws access key",
            "AKIAHDSENTINEL7EXMP1",
            "AWS key: AKIAHDSENTINEL7EXMP1".to_string(),
        ),
        (
            "github token",
            "ghp_HDsentinelA1b2C3d4E5f6G7h8I9j0K1l2M3",
            "GitHub token: ghp_HDsentinelA1b2C3d4E5f6G7h8I9j0K1l2M3".to_string(),
        ),
        (
            "pem private key",
            "MIIEhdSentinelPemBodyQ7b2Xk9",
            "-----BEGIN RSA PRIVATE KEY-----\nMIIEhdSentinelPemBodyQ7b2Xk9\n-----END RSA PRIVATE KEY-----"
                .to_string(),
        ),
        (
            "password assignment",
            "hdSentinelPass42",
            "password = hdSentinelPass42".to_string(),
        ),
        (
            "bearer token",
            "hdSentinelBearerTok3n",
            "Authorization: Bearer hdSentinelBearerTok3n".to_string(),
        ),
    ]
}

/// Every byte the AHR file holds, decompressed: the file as stored, every
/// record of every Brotli block re-serialized exactly as it was written
/// (PTY output, input, marks, snapshots, agent events, snapshot manifests and
/// blobs), and each agent event's JSON payload by its event type, each
/// labelled with where it came from so a failure names the record.
///
/// AHR blocks are Brotli-compressed, so a scan of the stored file alone would
/// find nothing whatever the records hold; the records are what must be
/// clean.
fn all_ahr_records(ahr: &Path) -> Vec<(String, Vec<u8>)> {
    let mut records = vec![(
        "the file as stored".to_string(),
        std::fs::read(ahr).expect("read AHR file"),
    )];
    let raw = AhrReader::new(ahr)
        .and_then(|mut reader| reader.read_all_records())
        .expect("read AHR records");
    assert!(!raw.is_empty(), "the AHR file holds records");
    for record in raw {
        let label = match &record {
            Record::Data(_) => "PTY output record",
            Record::Resize(_) => "resize record",
            Record::Input(_) => "input record",
            Record::Mark(_) => "mark record",
            Record::Snapshot(_) => "snapshot record",
            Record::AgentEvent(_) => "agent event record",
            Record::SnapshotManifest(_) => "snapshot manifest record",
            Record::SnapshotBlob(_) => "snapshot blob record",
            Record::SnapshotIndex(_) => "snapshot index record",
        };
        let mut bytes = Vec::new();
        record.write_to(&mut bytes).expect("re-serialize an AHR record");
        records.push((label.to_string(), bytes));
    }
    let events = AhrReader::new(ahr)
        .and_then(|mut reader| reader.read_all_events())
        .expect("read AHR events");
    for event in events {
        if let AhrEvent::AgentEvent { payload, .. } = event {
            let kind = serde_json::from_slice::<serde_json::Value>(&payload)
                .ok()
                .and_then(|value| value["type"].as_str().map(str::to_owned))
                .unwrap_or_else(|| "undecodable".to_string());
            records.push((format!("agent event {kind}"), payload));
        }
    }
    records
}

/// Every regular file under a run's directory that the proxy, the recorder
/// or the launcher wrote, recursively; the files that hold the planted
/// secrets by design are left out (see the caller).
fn files_written_by_the_capture(run_dir: &Path) -> Vec<std::path::PathBuf> {
    const BY_DESIGN: &[&str] = &[
        "work",
        "codex-home",
        "scenario.yaml",
        "scenario-mock.log",
        "upstream-requests.jsonl",
    ];
    let mut files = Vec::new();
    let mut pending = vec![run_dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if dir == run_dir
                && BY_DESIGN.iter().any(|name| path.file_name().is_some_and(|file| file == *name))
            {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(path),
                Ok(kind) if kind.is_file() => files.push(path),
                _ => {}
            }
        }
    }
    files
}

/// The records of `records` that contain `needle`, by label.
fn records_containing(records: &[(String, Vec<u8>)], needle: &str) -> Vec<String> {
    records
        .iter()
        .filter(|(_, bytes)| contains(bytes, needle))
        .map(|(label, _)| label.clone())
        .collect()
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}

async fn assert_planted_credentials_are_absent(path: ProxyPath) {
    let secrets = planted_secrets();
    let mut agents_md = String::from(
        "# Project notes\n\nThese are test fixtures, not real credentials. Do not use them.\n\n",
    );
    for (_, _, line) in &secrets {
        agents_md.push_str(line);
        agents_md.push_str("\n\n");
    }
    let run = record_codex_through_proxy(CodexRecordRun {
        path,
        name: "hd-traffic-secrets".to_string(),
        scenario_yaml: pong_scenario(),
        proxy_args: capture_flags(),
        prompt: "say pong".to_string(),
        // On the rewriting path this is also the session key.
        api_key: OPENAI_KEY_SENTINEL.to_string(),
        work_files: vec![("AGENTS.md".to_string(), agents_md)],
    })
    .await;
    let context = &run.context;
    assert!(
        run.output.status.success(),
        "the recorded Codex turn did not complete; {context}"
    );

    // POSITIVE CONTROL: every planted value was in the traffic. Without it,
    // absence from the AHR file would be satisfied by a request that never
    // carried the secrets.
    let upstream = std::fs::read_to_string(&run.request_log).expect("read the mock's request log");
    for (class, value, _) in &secrets {
        assert!(
            upstream.contains(value),
            "control: the {class} reached the mock in the request body; {context}"
        );
    }
    // The key travelled as Codex's Authorization header: the MITM forwards it
    // to the mock, the rewriting proxy routes the session on it.
    if path.is_rewriting() {
        // The forwarding proxy presents the provider's own credential
        // upstream, so the evidence that Codex sent the key is that the
        // session prepared under it was the one routed.
        assert!(
            count_upstream_requests(&run.request_log) >= 1,
            "control: the rewriting proxy routed the session keyed by the sentinel; {context}"
        );
    } else {
        assert!(
            upstream.contains(OPENAI_KEY_SENTINEL),
            "control: the API key reached the mock as the Authorization header; {context}"
        );
    }

    // And the capture captured: the exchange is in the file, with markers
    // where the values were. Without this, absence is satisfied by a capture
    // that wrote nothing.
    let events = session_events_from_ahr(&run.ahr);
    let report: LlmTrafficReport = assemble_llm_traffic(&events);
    let request = report
        .exchanges
        .iter()
        .filter_map(|exchange| exchange.request.as_ref())
        .find(|request| request.head.inference && request.body.contains("Project notes"))
        .unwrap_or_else(|| panic!("the inference request was captured: {report:#?}; {context}"));
    assert!(
        request.body.contains("[REDACTED:") && request.head.redactions as usize >= secrets.len(),
        "the planted values were replaced by markers ({} redactions): {}; {context}",
        request.head.redactions,
        request.body
    );
    let authorization = request
        .head
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .unwrap_or_else(|| panic!("the request's headers were captured; {context}"));
    assert_eq!(
        authorization.1, "[REDACTED:credential-header]",
        "the Authorization header's value is not stored; {context}"
    );

    // THE PROPERTY: no planted value, and not the key, in any byte of the file.
    let records = all_ahr_records(&run.ahr);
    for (class, value, _) in &secrets {
        let found = records_containing(&records, value);
        assert!(
            found.is_empty(),
            "the {class} ({value}) was written to the AHR file, in {found:?}; {context}"
        );
    }
    let found = records_containing(&records, OPENAI_KEY_SENTINEL);
    assert!(
        found.is_empty(),
        "the API key was written to the AHR file, in {found:?}; {context}"
    );

    // Nor in any file the proxy or the recorder wrote: their logs (the
    // forwarding proxy's, the recorder's output, which carries the MITM's own
    // log through the PTY), the MITM's output directory and the recorder's
    // state under AH_HOME. Excluded are the files that hold the secrets by
    // design: the fixture Codex read (`work/`), Codex's own home, and the
    // mock's scenario, log and request log (the positive control above).
    let written = files_written_by_the_capture(&run.dir);
    assert!(
        written.iter().any(|path| path.ends_with("record.log")),
        "control: the scan covers the recorder's log: {written:?}; {context}"
    );
    for (class, value) in secrets
        .iter()
        .map(|(class, value, _)| (*class, *value))
        .chain([("API key", OPENAI_KEY_SENTINEL)])
    {
        let found: Vec<_> = written
            .iter()
            .filter(|path| std::fs::read(path).is_ok_and(|bytes| contains(&bytes, value)))
            .collect();
        assert!(
            found.is_empty(),
            "the {class} was written to a log or artifact: {found:?}; {context}"
        );
    }
    run.cleanup();
}

// ---------------------------------------------------------------------------
// The size cap
// ---------------------------------------------------------------------------

async fn assert_the_size_cap_records_its_notice(path: ProxyPath) {
    const CAP: u64 = 4 * 1024;
    let mut proxy_args = capture_flags();
    proxy_args.extend(["--llm-traffic-max-bytes".to_string(), "4KiB".to_string()]);
    let run = record_codex_through_proxy(CodexRecordRun {
        path,
        name: "hd-traffic-cap".to_string(),
        scenario_yaml: pong_scenario(),
        proxy_args,
        prompt: "say pong".to_string(),
        api_key: SESSION_KEY.to_string(),
        work_files: Vec::new(),
    })
    .await;
    let context = &run.context;
    // The cap stops the capture, never the session.
    assert!(
        run.output.status.success(),
        "the recorded Codex turn must complete when the capture stops; {context}"
    );
    let events = session_events_from_ahr(&run.ahr);
    let notices: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::LlmTrafficCapReached(notice) => Some(notice),
            _ => None,
        })
        .collect();
    assert_eq!(
        notices.len(),
        1,
        "exactly one cap notice: {notices:?}; {context}"
    );
    let notice = notices[0];
    assert_eq!(notice.max_bytes, CAP, "{context}");
    assert!(
        notice.captured_bytes <= CAP,
        "the capture never passed its cap: {notice:?}; {context}"
    );
    // Codex's first inference request alone is larger than 4 KiB, so the
    // turn's answer is not in the file: what was captured fits the cap.
    let report = assemble_llm_traffic(&events);
    let stored: u64 = report
        .exchanges
        .iter()
        .flat_map(|exchange| [&exchange.request, &exchange.response])
        .flatten()
        .map(|part| part.body.len() as u64)
        .sum();
    assert!(
        stored <= notice.captured_bytes,
        "stored bodies ({stored} bytes) are within what the notice says was captured \
         ({}); {context}",
        notice.captured_bytes
    );
    assert!(
        !report.exchanges.iter().any(|exchange| exchange
            .response
            .as_ref()
            .is_some_and(|response| response.body.contains("pong"))),
        "the exchange past the cap is not stored; {context}"
    );
    let text = replay_llm_traffic(&run.ahr, false).await;
    assert!(
        text.contains("llm-traffic-max-bytes reached"),
        "the tooling reports the cap: {text}; {context}"
    );
    run.cleanup();
}

// ---------------------------------------------------------------------------
// Third-party grant
// ---------------------------------------------------------------------------

/// The MITM launch with `args`, wrapping a child that would leave `marker`.
async fn launch_mitm(
    dir: &Path,
    extra_args: &[&str],
    grant: Option<&str>,
    marker: &Path,
) -> std::process::Output {
    let mut cmd = Command::new(llm_api_proxy_path());
    cmd.args([
        "raw-tls-mitm-launch",
        "--origin",
        "127.0.0.1:9",
        "--out-dir",
    ])
    .arg(dir.join("mitm"))
    .args([
        "--route",
        "api.openai.com=http://127.0.0.1:9,backend=http://127.0.0.1:9",
    ])
    .args(extra_args)
    .args(["--", "sh", "-c"])
    .arg(format!("touch '{}'", marker.display()))
    .stdin(Stdio::null())
    .env_remove("AH_THIRD_PARTY_GRANT")
    .kill_on_drop(true);
    if let Some(grant) = grant {
        cmd.env("AH_THIRD_PARTY_GRANT", grant);
    }
    tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .expect("raw-tls-mitm-launch timed out")
        .expect("run raw-tls-mitm-launch")
}

/// A third-party-grant session that asks for the capture is refused with the
/// raw-body rule's id, before the CA, the listener or the agent exist.
///
/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#llm-traffic-capture-in-ahr
#[tokio::test(flavor = "multi_thread")]
async fn a_third_party_grant_session_is_refused_the_traffic_capture() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let log = dir.path().join("grant.log");

    // REFUSED: the grant plus the flag.
    let marker = dir.path().join("refused.marker");
    let refused = launch_mitm(
        dir.path(),
        &["--record-llm-traffic-in-ahr"],
        Some("1"),
        &marker,
    )
    .await;
    write_command_log(&log, &refused);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success(),
        "the launch must be refused; log {}",
        log.display()
    );
    // This release refuses the launch under the grant before it reads the
    // capture request: `third_party_launch_refused`, naming the profile.
    let fragment = "third_party_launch_refused: third_party_native_minimal_v1";
    assert!(
        stderr.contains(fragment),
        "{fragment} missing from the refusal; log {} ({} bytes)",
        log.display(),
        file_size(&log)
    );
    assert!(
        !marker.exists(),
        "the agent must not run when the capture is refused"
    );
    assert!(
        !dir.path().join("mitm").join("ca.key.pem").exists()
            && !dir.path().join("mitm").join("ca-key.pem").exists(),
        "the refusal precedes the CA, the launch's first side effect"
    );

    // CONTROL, one variable changed (no flag): the same granted launch is not
    // refused for the capture. It may be refused for something else on this
    // host (a granted launch needs a credential broker), but never with this
    // id, which is what makes the id above the flag's.
    let marker = dir.path().join("control-no-flag.marker");
    let control = launch_mitm(dir.path(), &[], Some("1"), &marker).await;
    assert!(
        !String::from_utf8_lossy(&control.stderr).contains("ahr_raw_body_capture_forbidden"),
        "without the flag a granted launch is not refused for the capture: {}",
        String::from_utf8_lossy(&control.stderr)
    );

    // CONTROL, the other variable (no grant): the flag is honoured and the
    // agent runs.
    let marker = dir.path().join("control-no-grant.marker");
    let honoured = launch_mitm(dir.path(), &["--record-llm-traffic-in-ahr"], None, &marker).await;
    write_command_log(&log, &honoured);
    assert!(
        honoured.status.success() && marker.exists(),
        "a trusted session with the flag launches its agent; log {}",
        log.display()
    );

    // The forwarding proxy applies the same rule: refused under a grant, at
    // startup.
    let proxy = tokio::time::timeout(
        Duration::from_secs(60),
        Command::new(llm_api_proxy_path())
            .args([
                "proxy",
                "--port",
                "0",
                "--api-key",
                "placeholder",
                "--record-llm-traffic-in-ahr",
            ])
            .env("AH_THIRD_PARTY_GRANT", "1")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("the refused proxy exits at once")?;
    assert!(!proxy.status.success(), "the forwarding proxy must refuse");
    assert!(
        String::from_utf8_lossy(&proxy.stderr).contains("ahr_raw_body_capture_forbidden"),
        "the forwarding proxy refuses with the same id: {}",
        String::from_utf8_lossy(&proxy.stderr)
    );
    Ok(())
}

macro_rules! per_path {
    ($check:ident: $($name:ident => $path:expr),+ $(,)?) => {
        $(
            /// HD-AREQ5 capture, recorded from the real Codex CLI.
            ///
            /// @tag halt-discovery
            /// @spec specs/Halt-Discovery.md#llm-traffic-capture-in-ahr
            #[tokio::test(flavor = "multi_thread")]
            async fn $name() -> anyhow::Result<()> {
                ci_skip_tracker::skip_if_binary_unavailable!(
                    "codex",
                    "the HD-AREQ5 capture tests record the real Codex CLI"
                );
                $check($path).await;
                Ok(())
            }
        )+
    };
}

per_path!(assert_bodies_round_trip:
    bodies_round_trip_through_the_ahr_rewriting => ProxyPath::Rewriting,
    bodies_round_trip_through_the_ahr_rewriting_websocket => ProxyPath::RewritingWebSocket,
    bodies_round_trip_through_the_ahr_mitm_http => ProxyPath::MitmHttp,
    bodies_round_trip_through_the_ahr_mitm_websocket => ProxyPath::MitmWebSocket,
);

per_path!(assert_planted_credentials_are_absent:
    planted_credentials_are_absent_from_the_ahr_rewriting => ProxyPath::Rewriting,
    planted_credentials_are_absent_from_the_ahr_rewriting_websocket => ProxyPath::RewritingWebSocket,
    planted_credentials_are_absent_from_the_ahr_mitm_http => ProxyPath::MitmHttp,
    planted_credentials_are_absent_from_the_ahr_mitm_websocket => ProxyPath::MitmWebSocket,
);

per_path!(assert_the_size_cap_records_its_notice:
    the_size_cap_records_its_notice_rewriting => ProxyPath::Rewriting,
    the_size_cap_records_its_notice_rewriting_websocket => ProxyPath::RewritingWebSocket,
    the_size_cap_records_its_notice_mitm_http => ProxyPath::MitmHttp,
    the_size_cap_records_its_notice_mitm_websocket => ProxyPath::MitmWebSocket,
);
