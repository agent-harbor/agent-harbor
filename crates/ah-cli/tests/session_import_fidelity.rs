// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet Session Archive FSA3: `ah session import` converts a native session
//! faithfully (`specs/Fleet-Session-Archive.md` Goal 3 and §3 "Upload format",
//! "Native-file check" and "`converter_version`"; plan
//! `milestones/2026-10-21-Fleet-Session-Archive.milestones.org`, FSA3).
//!
//! Each test imports a synthetic Claude Code, Codex or AntiGravity session
//! that has a sub-agent (where the format has sub-agent transcripts), a record
//! of a type no converter knows, and a pull-request URL that appears only in a
//! tool result, and asserts on the AHR the import writes:
//!
//! - every frame keeps its native record's timestamp, frame 1 included (the
//!   falsifying mutation of the plan: stamping the session information with
//!   `now()` makes `assert_native_timestamps` fail);
//! - the provenance: origin host, native session ID, native path,
//!   `converter_version`, cwd, git branch, agent, agent version and model;
//! - the sub-agent is a session of its own whose parent is the parent
//!   session's native ID;
//! - the unknown record is carried raw, verbatim;
//! - the URL is in the AHR;
//! - frames are numbered from 1, every payload decodes as `SessionEvent`, and
//!   the REST server's own reader (`visit_session_events`) visits every frame
//!   without skipping one.
//!
//! The `*_keeps_every_record` tests do the same for the other formats the
//! import reads (Gemini, Qwen, Copilot, Grok, Goose JSONL and `sessions.db`,
//! OpenCode `opencode.db` and `storage/`, an AntiGravity trajectory store):
//! besides the timestamps, provenance and URL, a record the agent writes that
//! maps to no event and a record of an unknown type are each carried raw,
//! once. Their session watchers drop both; the import must not (Goal 3).
//!
//! `conversion_is_prefix_stable_*` convert every line prefix of each fixture
//! (and the prefix plus half of the next line) at the same path, and require
//! the frames to be a prefix of the whole file's, with identical sequence
//! numbers.
//!
//! No mock is used: the tests run the real conversion over real files, read
//! the AHR with the real reader, and (in `cli_import_reports_provenance`) run
//! the real `ah` binary. The fixtures are synthetic and minimal, shaped after
//! the formats documented in `docs/research/` and, for Codex sub-agents, the
//! `SessionMeta` of `third-party/codex/codex-rs/protocol/src/protocol.rs`. No
//! real transcript was read to write them.
//!
//! Each test writes its details to its own log under
//! `target/test-logs/session_import_fidelity/`, printed only on failure.

use ah_process_output::ReliableOutput;
#[path = "common/agy_fixture.rs"]
mod agy_fixture;
#[path = "common/failure_log.rs"]
mod failure_log;

use std::path::{Path, PathBuf};
use std::process::Command;

use ah_cli::session_file_cmd::{
    NativeSessionImportResult, SessionFileAgent, import_native_session_file_to_ahr_with,
};
use ah_cli::session_import::{
    CONVERTER_VERSION, ConversionMode, EmptySession, IMPORT_EXTENSION_FIELD, ImportOptions,
    ParentRelation, convert_native_session,
};
use ah_recorder::AhrReader;
use ah_recorder::ahr_events::AhrEvent;
use ah_rest_api_contract::SessionEvent;
use chrono::{DateTime, Utc};
use failure_log::FailureLog;
use serde_json::{Value, json};
use tempfile::TempDir;

const ORIGIN_HOST: &str = "fsa-synthetic-host";
const SUITE: &str = "session_import_fidelity";

/// One frame of an imported AHR, as read back.
#[derive(Debug, Clone)]
struct Frame {
    ts_ns: u64,
    seq: u32,
    payload: Value,
}

impl Frame {
    fn extension(&self) -> Option<&Value> {
        self.payload.get(IMPORT_EXTENSION_FIELD)
    }

    fn is_record(&self, record: &str) -> bool {
        self.extension().and_then(|extension| extension.get("record")) == Some(&json!(record))
    }
}

fn read_frames(path: &Path) -> Vec<Frame> {
    let mut reader = AhrReader::new(path).expect("open imported AHR");
    let mut frames = Vec::new();
    while let Some(block) = reader.read_next_block().expect("read AHR block") {
        for event in block {
            match event {
                AhrEvent::AgentEvent {
                    ts_ns,
                    event_idx,
                    payload,
                    ..
                } => frames.push(Frame {
                    ts_ns,
                    seq: event_idx,
                    payload: serde_json::from_slice(&payload).expect("payload is JSON"),
                }),
                other => panic!("an import writes only agent events, got {other:?}"),
            }
        }
    }
    frames
}

fn ts(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("fixture timestamp")
        .with_timezone(&Utc)
}

fn ns(text: &str) -> u64 {
    ts(text).timestamp_nanos_opt().expect("in range") as u64
}

fn write_lines(path: &Path, lines: &[String]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create fixture dir");
    }
    let mut text = lines.join("\n");
    text.push('\n');
    std::fs::write(path, text).expect("write fixture");
}

fn options(agent: SessionFileAgent) -> ImportOptions {
    ImportOptions {
        source_agent: Some(agent),
        origin_host: Some(ORIGIN_HOST.to_string()),
    }
}

async fn import(
    log: &mut FailureLog,
    input: &Path,
    agent: SessionFileAgent,
    output: &Path,
) -> NativeSessionImportResult {
    let result = import_native_session_file_to_ahr_with(input, &options(agent), Some(output))
        .await
        .expect("import the synthetic session");
    log.note(&format!(
        "import result:\n{}",
        serde_json::to_string_pretty(&result).expect("result JSON")
    ));
    result
}

/// The frame rules every imported AHR follows (§3 "Upload format").
fn assert_frame_contract(log: &mut FailureLog, ahr: &Path, frames: &[Frame]) {
    log.note(&format!(
        "frames of {}:\n{}",
        ahr.display(),
        frames
            .iter()
            .map(|frame| format!("{} {} {}", frame.seq, frame.ts_ns, frame.payload))
            .collect::<Vec<_>>()
            .join("\n")
    ));
    assert!(!frames.is_empty(), "no frames in {}", ahr.display());
    for (index, frame) in frames.iter().enumerate() {
        assert_eq!(frame.seq as usize, index + 1, "frames are numbered from 1");
        serde_json::from_value::<SessionEvent>(frame.payload.clone()).unwrap_or_else(|error| {
            panic!("frame {} is not SessionEvent JSON: {error}", frame.seq)
        });
    }
    let visited = ah_rest_server::ahr_events::visit_session_events(ahr, |_| {})
        .expect("the server reads the imported AHR");
    assert_eq!(visited, frames.len(), "the server reader skipped a frame");
}

/// Every frame's timestamp is one of the native records' own, frame 1 is
/// the first record's, and the event timestamp agrees with the record's.
fn assert_native_timestamps(frames: &[Frame], native: &[&str]) {
    let native_ns: Vec<u64> = native.iter().map(|text| ns(text)).collect();
    assert_eq!(
        frames[0].ts_ns, native_ns[0],
        "frame 1 (the session information) carries the first native record's timestamp"
    );
    for frame in frames {
        assert!(
            native_ns.contains(&frame.ts_ns),
            "frame {} has timestamp {} ns, which no native record has",
            frame.seq,
            frame.ts_ns
        );
        let event_ms = frame.payload.get("timestamp").and_then(Value::as_u64);
        assert_eq!(
            event_ms,
            Some(frame.ts_ns / 1_000_000),
            "frame {}: the event's timestamp (ms) is the record's",
            frame.seq
        );
    }
}

fn session_info(frames: &[Frame]) -> Vec<&Value> {
    frames
        .iter()
        .filter(|frame| frame.is_record("session_info"))
        .filter_map(Frame::extension)
        .collect()
}

fn assert_header(frames: &[Frame], agent: &str, native_path: &Path, native_id: &str) {
    let header = frames[0].extension().expect("frame 1 is the session information");
    assert_eq!(header["record"], "session_info");
    assert_eq!(header["converter_version"], json!(CONVERTER_VERSION));
    assert_eq!(header["agent"], agent);
    assert_eq!(header["origin_host"], ORIGIN_HOST);
    assert_eq!(
        header["native_path"],
        native_path.to_string_lossy().as_ref()
    );
    assert_eq!(header["native_session_id"], native_id);
}

/// The raw frame of the native line `line`, which must be the only one.
fn assert_carried_raw(frames: &[Frame], line: &str, native_type: &str) {
    let raw: Vec<&Frame> = frames
        .iter()
        .filter(|frame| {
            frame.is_record("native")
                && frame.extension().and_then(|extension| extension.get("native_type"))
                    == Some(&json!(native_type))
        })
        .collect();
    assert_eq!(raw.len(), 1, "the {native_type} record is carried raw once");
    assert_eq!(raw[0].payload["type"], "log");
    assert_eq!(
        raw[0].payload["message"], line,
        "the raw record is verbatim"
    );
    assert_eq!(
        raw[0].extension().and_then(|extension| extension.get("reason")),
        Some(&json!("not_understood"))
    );
}

fn tool_outputs(frames: &[Frame]) -> Vec<String> {
    frames
        .iter()
        .filter(|frame| frame.payload["type"] == "tool_result")
        .filter_map(|frame| frame.payload["tool_output"].as_str().map(str::to_string))
        .collect()
}

fn assert_url_in_tool_result(frames: &[Frame], url: &str) {
    assert!(
        tool_outputs(frames).iter().any(|output| output.contains(url)),
        "the PR URL is in a tool result"
    );
}

// ---------------------------------------------------------------------------
// Claude Code
// ---------------------------------------------------------------------------

const CLAUDE_SESSION: &str = "11111111-2222-4333-8444-555555555555";
const CLAUDE_URL: &str = "https://github.com/example-org/example-repo/pull/4242";
const CLAUDE_TIMES: &[&str] = &[
    "2026-01-02T03:04:05.000Z",
    "2026-01-02T03:04:06.250Z",
    "2026-01-02T03:04:07.500Z",
    "2026-01-02T03:04:08.000Z",
    "2026-01-02T03:04:09.000Z",
];
const CLAUDE_SUB_TIMES: &[&str] = &["2026-01-02T03:05:00.000Z", "2026-01-02T03:05:01.000Z"];

fn claude_record(fields: Value) -> String {
    let mut record = json!({
        "parentUuid": null,
        "isSidechain": false,
        "userType": "external",
        "cwd": "/synthetic/claude-work",
        "sessionId": CLAUDE_SESSION,
        "version": "9.9.1",
        "gitBranch": "fsa-branch",
    });
    for (key, value) in fields.as_object().expect("object") {
        record[key] = value.clone();
    }
    record.to_string()
}

fn claude_lines() -> Vec<String> {
    vec![
        claude_record(json!({
            "type": "user", "uuid": "u1", "timestamp": CLAUDE_TIMES[0],
            "message": {"role": "user", "content": "Open a pull request for the fixture."},
        })),
        claude_record(json!({
            "type": "assistant", "uuid": "a1", "parentUuid": "u1", "timestamp": CLAUDE_TIMES[1],
            "message": {"role": "assistant", "model": "claude-synthetic-1", "content": [
                {"type": "thinking", "thinking": "Plan the synthetic PR."},
                {"type": "text", "text": "Opening the PR."},
                {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {
                    "command": "gh pr create --title Synthetic --body 'A synthetic PR body sentence.'"
                }},
                {"type": "tool_use", "id": "toolu_2", "name": "Task", "input": {
                    "description": "Check the fixture", "prompt": "Check it."
                }},
            ]},
        })),
        claude_record(json!({
            "type": "user", "uuid": "u2", "parentUuid": "a1", "timestamp": CLAUDE_TIMES[2],
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1",
                 "content": [{"type": "text", "text": CLAUDE_URL}], "is_error": false},
            ]},
        })),
        claude_record(json!({
            "type": "fsa-synthetic-future-record", "uuid": "x1", "timestamp": CLAUDE_TIMES[3],
            "payload": {"marker": "UNKNOWN-CLAUDE-RECORD"},
        })),
        claude_record(json!({
            "type": "assistant", "uuid": "a2", "parentUuid": "u2", "timestamp": CLAUDE_TIMES[4],
            "gitBranch": "fsa-branch-2",
            "message": {"role": "assistant", "model": "claude-synthetic-1",
                        "content": [{"type": "text", "text": "Done."}]},
        })),
    ]
}

fn claude_sub_agent_lines() -> Vec<String> {
    [
        json!({"type": "user", "uuid": "s1", "timestamp": CLAUDE_SUB_TIMES[0], "isSidechain": true,
               "agentId": "a1b2c3", "message": {"role": "user", "content": "Check it."}}),
        json!({"type": "assistant", "uuid": "s2", "parentUuid": "s1", "isSidechain": true,
               "agentId": "a1b2c3", "timestamp": CLAUDE_SUB_TIMES[1],
               "message": {"role": "assistant", "model": "claude-synthetic-1",
                           "content": [{"type": "text", "text": "Checked."}]}}),
    ]
    .into_iter()
    .map(claude_record)
    .collect()
}

/// `<root>/projects/-synthetic-claude-work/<session>.jsonl` and its
/// sub-agent transcript.
fn claude_fixture(root: &Path) -> (PathBuf, PathBuf) {
    let project = root.join("projects/-synthetic-claude-work");
    let parent = project.join(format!("{CLAUDE_SESSION}.jsonl"));
    let sub_agent = project.join(CLAUDE_SESSION).join("subagents/agent-a1b2c3.jsonl");
    write_lines(&parent, &claude_lines());
    write_lines(&sub_agent, &claude_sub_agent_lines());
    (parent, sub_agent)
}

#[tokio::test]
async fn claude_code_session_imports_faithfully() {
    let mut log = FailureLog::new(SUITE, "claude_code_session_imports_faithfully");
    let temp = TempDir::new().expect("temp dir");
    let (parent, sub_agent) = claude_fixture(temp.path());
    let output = temp.path().join("out/claude.ahr");

    let result = import(&mut log, &parent, SessionFileAgent::ClaudeCode, &output).await;

    let provenance = &result.provenance;
    assert_eq!(provenance.agent, SessionFileAgent::ClaudeCode);
    assert_eq!(provenance.native_session_id, CLAUDE_SESSION);
    assert_eq!(provenance.native_path, parent);
    assert_eq!(provenance.origin_host, ORIGIN_HOST);
    assert_eq!(provenance.converter_version, CONVERTER_VERSION);
    assert_eq!(provenance.cwd.as_deref(), Some("/synthetic/claude-work"));
    assert_eq!(provenance.git_branch.as_deref(), Some("fsa-branch"));
    assert_eq!(provenance.agent_version.as_deref(), Some("9.9.1"));
    assert_eq!(provenance.model.as_deref(), Some("claude-synthetic-1"));
    assert_eq!(provenance.parent_native_session_id, None);
    assert_eq!(provenance.first_record_at, Some(ts(CLAUDE_TIMES[0])));
    assert_eq!(provenance.last_record_at, Some(ts(CLAUDE_TIMES[4])));
    assert_eq!(result.mode, ConversionMode::Lines);
    assert!(result.prefix_stable);

    let frames = read_frames(&output);
    assert_frame_contract(&mut log, &output, &frames);
    assert_native_timestamps(&frames, CLAUDE_TIMES);
    assert_header(&frames, "claude-code", &parent, CLAUDE_SESSION);
    let infos = session_info(&frames);
    assert!(
        infos.iter().any(|info| info["git_branch"] == "fsa-branch-2"),
        "the branch switch is kept"
    );
    assert!(infos.iter().any(|info| info["model"] == "claude-synthetic-1"));
    assert!(infos.iter().any(|info| info["agent_version"] == "9.9.1"));
    assert!(infos.iter().any(|info| info["cwd"] == "/synthetic/claude-work"));
    assert_carried_raw(&frames, &claude_lines()[3], "fsa-synthetic-future-record");
    assert_url_in_tool_result(&frames, CLAUDE_URL);
    // Every block of the assistant record is kept: thinking, text and both
    // calls, the PR body inside the call's input.
    assert!(frames.iter().any(|frame| frame.payload["type"] == "thought"
        && frame.payload["thought"] == "Plan the synthetic PR."
        && frame.payload["reasoning"] == "session-file:thinking"));
    assert!(frames.iter().any(|frame| frame.payload["type"] == "thought"
        && frame.payload["thought"] == "Opening the PR."
        && frame.payload.get("reasoning").is_none()));
    let calls: Vec<&Frame> =
        frames.iter().filter(|frame| frame.payload["type"] == "tool_use").collect();
    assert_eq!(calls.len(), 2);
    assert!(
        calls[0].payload["tool_args"]
            .to_string()
            .contains("A synthetic PR body sentence.")
    );
    let result_frame = frames
        .iter()
        .find(|frame| frame.payload["type"] == "tool_result")
        .expect("tool result");
    assert_eq!(
        result_frame.payload["tool_name"], "Bash",
        "a result names its call's tool"
    );
    assert_eq!(result_frame.payload["tool_execution_id"], "toolu_1");

    // The sub-agent transcript is a session of its own, linked to its parent.
    assert_eq!(result.sub_agents.len(), 1);
    let sub = &result.sub_agents[0];
    assert_eq!(sub.input, sub_agent);
    assert_eq!(
        sub.output,
        temp.path().join("out/claude.subagents/agent-a1b2c3.ahr")
    );
    assert_eq!(sub.provenance.native_session_id, "agent-a1b2c3");
    assert_eq!(
        sub.provenance.parent_native_session_id.as_deref(),
        Some(CLAUDE_SESSION)
    );
    assert_eq!(
        sub.provenance.parent_relation,
        Some(ParentRelation::SubAgent)
    );
    assert_eq!(sub.provenance.origin_host, ORIGIN_HOST);
    let sub_frames = read_frames(&sub.output);
    assert_frame_contract(&mut log, &sub.output, &sub_frames);
    assert_native_timestamps(&sub_frames, CLAUDE_SUB_TIMES);
    assert_header(&sub_frames, "claude-code", &sub_agent, "agent-a1b2c3");
    assert_eq!(
        sub_frames[0].extension().expect("header")["parent_native_session_id"],
        CLAUDE_SESSION
    );
}

const CLAUDE_FORK_SESSION: &str = "11111111-2222-4333-8444-666666666666";
const CLAUDE_LINKED_PR: &str = "https://github.com/example-org/example-repo/pull/4343";

/// A forked Claude Code transcript that links a pull request: the fork names
/// its origin in a `fork-context-ref` record, and the link is a `pr-link`
/// record whose URL appears nowhere else (FSA2 round E: both are Claude
/// Code's own metadata records, which the session watcher ignores by design).
fn claude_fork_lines() -> Vec<String> {
    let record = |fields: Value| {
        let mut record = json!({"sessionId": CLAUDE_FORK_SESSION, "cwd": "/synthetic/claude-work",
                                "version": "9.9.1", "gitBranch": "fsa-branch"});
        for (key, value) in fields.as_object().expect("object") {
            record[key] = value.clone();
        }
        record.to_string()
    };
    vec![
        // The key set of the record Claude Code writes, without session fields.
        json!({"type": "fork-context-ref", "agentId": "agent-fork", "contextLength": 2,
               "parentLastUuid": "u2", "parentSessionId": CLAUDE_SESSION})
        .to_string(),
        record(
            json!({"type": "user", "uuid": "f1", "timestamp": CLAUDE_TIMES[0],
                      "message": {"role": "user", "content": "Continue the PR."}}),
        ),
        record(
            json!({"type": "pr-link", "prNumber": 4343, "prUrl": CLAUDE_LINKED_PR,
                      "prRepository": "example-org/example-repo", "timestamp": CLAUDE_TIMES[1]}),
        ),
        record(
            json!({"type": "assistant", "uuid": "f2", "timestamp": CLAUDE_TIMES[2],
                      "message": {"role": "assistant", "model": "claude-synthetic-1",
                                  "content": [{"type": "text", "text": "Continued."}]}}),
        ),
    ]
}

#[tokio::test]
async fn claude_code_fork_keeps_its_origin_and_linked_pull_request() {
    let mut log = FailureLog::new(
        SUITE,
        "claude_code_fork_keeps_its_origin_and_linked_pull_request",
    );
    let temp = TempDir::new().expect("temp dir");
    let input = temp.path().join(format!(
        "projects/-synthetic-claude-work/{CLAUDE_FORK_SESSION}.jsonl"
    ));
    write_lines(&input, &claude_fork_lines());
    let output = temp.path().join("out/claude-fork.ahr");

    let result = import(&mut log, &input, SessionFileAgent::ClaudeCode, &output).await;

    let provenance = &result.provenance;
    assert_eq!(provenance.native_session_id, CLAUDE_FORK_SESSION);
    assert_eq!(
        provenance.parent_native_session_id.as_deref(),
        Some(CLAUDE_SESSION)
    );
    assert_eq!(provenance.parent_relation, Some(ParentRelation::Fork));
    let frames = read_frames(&output);
    assert_frame_contract(&mut log, &output, &frames);
    let infos = session_info(&frames);
    assert!(
        infos.iter().any(|info| info["parent_native_session_id"] == CLAUDE_SESSION
            && info["parent_relation"] == "fork"),
        "the AHR records the fork's origin"
    );
    let link = infos
        .iter()
        .find(|info| info.get("pr_url").is_some())
        .expect("the linked pull request is session information");
    assert_eq!(link["pr_url"], CLAUDE_LINKED_PR);
    assert_eq!(link["pr_number"], 4343);
    assert_eq!(link["pr_repository"], "example-org/example-repo");
    // Both metadata records are also kept verbatim.
    let lines = claude_fork_lines();
    assert_line_raw(&frames, &lines[0], "no_session_event");
    assert_line_raw(&frames, &lines[2], "no_session_event");
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

const CODEX_SESSION: &str = "01a00000-0000-7000-8000-000000000001";
const CODEX_SUB_SESSION: &str = "01a00000-0000-7000-8000-000000000002";
const CODEX_FORK_SESSION: &str = "01a00000-0000-7000-8000-000000000003";
const CODEX_URL: &str = "https://github.com/example-org/example-repo/pull/5151";
const CODEX_TIMES: &[&str] = &[
    "2026-01-03T04:00:00.000Z",
    "2026-01-03T04:00:01.000Z",
    "2026-01-03T04:00:02.000Z",
    "2026-01-03T04:00:03.000Z",
    "2026-01-03T04:00:04.000Z",
    "2026-01-03T04:00:05.000Z",
    "2026-01-03T04:00:06.000Z",
];

fn codex_meta(time: &str, id: &str, extra: Value) -> String {
    let mut payload = json!({
        "id": id, "timestamp": time, "cwd": "/synthetic/codex-work",
        "originator": "codex_cli_rs", "cli_version": "0.999.0", "source": "cli",
        "git": {"branch": "codex-branch", "commit_hash": "0000000",
                "repository_url": "https://example.invalid/repo.git"},
    });
    for (key, value) in extra.as_object().expect("object") {
        payload[key] = value.clone();
    }
    json!({"timestamp": time, "type": "session_meta", "payload": payload}).to_string()
}

fn codex_lines() -> Vec<String> {
    let t = CODEX_TIMES;
    vec![
        codex_meta(t[0], CODEX_SESSION, json!({})),
        json!({"timestamp": t[1], "type": "turn_context",
               "payload": {"cwd": "/synthetic/codex-work", "model": "gpt-synthetic-5",
                           "approval_policy": "never"}})
        .to_string(),
        json!({"timestamp": t[2], "type": "response_item",
               "payload": {"type": "message", "role": "user",
                           "content": [{"type": "input_text", "text": "Open the PR."}]}})
        .to_string(),
        json!({"timestamp": t[3], "type": "response_item",
               "payload": {"type": "function_call", "name": "shell", "call_id": "call_1",
                           "arguments": "{\"command\":[\"gh\",\"pr\",\"create\",\"--body\",\"A synthetic PR body sentence.\"]}"}})
        .to_string(),
        json!({"timestamp": t[4], "type": "response_item",
               "payload": {"type": "function_call_output", "call_id": "call_1",
                           "output": CODEX_URL}})
        .to_string(),
        json!({"timestamp": t[5], "type": "fsa_synthetic_future_record",
               "payload": {"marker": "UNKNOWN-CODEX-RECORD"}})
        .to_string(),
        json!({"timestamp": t[6], "type": "event_msg",
               "payload": {"type": "agent_message", "message": "Opened the PR."}})
        .to_string(),
    ]
}

fn codex_rollout(root: &Path, id: &str) -> PathBuf {
    root.join(format!(
        "sessions/2026/01/03/rollout-2026-01-03T04-00-00-{id}.jsonl"
    ))
}

#[tokio::test]
async fn codex_session_imports_faithfully() {
    let mut log = FailureLog::new(SUITE, "codex_session_imports_faithfully");
    let temp = TempDir::new().expect("temp dir");
    let parent = codex_rollout(temp.path(), CODEX_SESSION);
    write_lines(&parent, &codex_lines());
    let output = temp.path().join("out/codex.ahr");

    let result = import(&mut log, &parent, SessionFileAgent::Codex, &output).await;

    let provenance = &result.provenance;
    assert_eq!(provenance.agent, SessionFileAgent::Codex);
    assert_eq!(provenance.native_session_id, CODEX_SESSION);
    assert_eq!(provenance.native_path, parent);
    assert_eq!(provenance.origin_host, ORIGIN_HOST);
    assert_eq!(provenance.converter_version, CONVERTER_VERSION);
    assert_eq!(provenance.cwd.as_deref(), Some("/synthetic/codex-work"));
    assert_eq!(provenance.git_branch.as_deref(), Some("codex-branch"));
    assert_eq!(provenance.agent_version.as_deref(), Some("0.999.0"));
    assert_eq!(provenance.model.as_deref(), Some("gpt-synthetic-5"));
    assert_eq!(provenance.parent_native_session_id, None);
    assert!(
        result.sub_agents.is_empty(),
        "Codex threads are separate rollouts"
    );

    let frames = read_frames(&output);
    assert_frame_contract(&mut log, &output, &frames);
    assert_native_timestamps(&frames, CODEX_TIMES);
    assert_header(&frames, "codex", &parent, CODEX_SESSION);
    assert_carried_raw(&frames, &codex_lines()[5], "fsa_synthetic_future_record");
    assert_url_in_tool_result(&frames, CODEX_URL);
    let result_frame = frames
        .iter()
        .find(|frame| frame.payload["type"] == "tool_result")
        .expect("tool result");
    assert_eq!(result_frame.payload["tool_name"], "shell");
    // A record that maps to no event is kept raw rather than dropped.
    assert!(
        frames.iter().any(|frame| frame.is_record("native")
            && frame.payload["message"] == codex_lines()[6].as_str())
    );

    // A spawned sub-agent and a fork are sessions of their own, linked to
    // the thread they came from.
    for (id, extra, relation) in [
        (
            CODEX_SUB_SESSION,
            json!({"source": {"subagent": {"thread_spawn": {
                "parent_thread_id": CODEX_SESSION, "depth": 1}}}}),
            ParentRelation::SubAgent,
        ),
        (
            CODEX_FORK_SESSION,
            json!({"forked_from_id": CODEX_SESSION}),
            ParentRelation::Fork,
        ),
    ] {
        let child = codex_rollout(temp.path(), id);
        let mut lines = vec![codex_meta(CODEX_TIMES[0], id, extra)];
        lines.extend(codex_lines().into_iter().skip(1));
        write_lines(&child, &lines);
        let child_output = temp.path().join(format!("out/{id}.ahr"));
        let child_result = import(&mut log, &child, SessionFileAgent::Codex, &child_output).await;
        assert_eq!(child_result.provenance.native_session_id, id);
        assert_eq!(
            child_result.provenance.parent_native_session_id.as_deref(),
            Some(CODEX_SESSION)
        );
        assert_eq!(child_result.provenance.parent_relation, Some(relation));
        let child_frames = read_frames(&child_output);
        assert_frame_contract(&mut log, &child_output, &child_frames);
        assert!(
            session_info(&child_frames)
                .iter()
                .any(|info| info["parent_native_session_id"] == CODEX_SESSION),
            "the AHR records the parent"
        );
    }
}

// ---------------------------------------------------------------------------
// AntiGravity
// ---------------------------------------------------------------------------

const AGY_URL: &str = "https://github.com/example-org/example-repo/pull/6161";
const AGY_TIMES: &[&str] = &[
    "2026-01-04T05:00:00Z",
    "2026-01-04T05:00:01Z",
    "2026-01-04T05:00:02Z",
    "2026-01-04T05:00:03Z",
    "2026-01-04T05:00:04Z",
    "2026-01-04T05:00:05Z",
    "2026-01-04T05:00:06Z",
];

fn agy_lines() -> Vec<String> {
    let t = AGY_TIMES;
    vec![
        json!({"step_index": 0, "source": "SYSTEM", "type": "SYSTEM_MESSAGE", "status": "DONE",
               "created_at": t[0], "content": "synthetic scaffolding"})
        .to_string(),
        json!({"step_index": 1, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE",
               "created_at": t[1],
               "content": "<USER_REQUEST>\nOpen the PR.\n</USER_REQUEST>"})
        .to_string(),
        json!({"step_index": 2, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
               "created_at": t[2], "thinking": "Plan it.", "content": "Opening the PR.",
               "tool_calls": [{"name": "run_command", "args": {
                   "CommandLine": "\"gh pr create --body 'A synthetic PR body sentence.'\"",
                   "Cwd": "\"/synthetic/agy-work\""}}]})
        .to_string(),
        json!({"step_index": 3, "source": "MODEL", "type": "RUN_COMMAND", "status": "DONE",
               "created_at": t[3], "content": AGY_URL})
        .to_string(),
        json!({"step_index": 4, "source": "MODEL", "type": "FSA_SYNTHETIC_FUTURE_STEP",
               "status": "DONE", "created_at": t[4], "content": "UNKNOWN-AGY-RECORD"})
        .to_string(),
        json!({"step_index": 5, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
               "created_at": t[5],
               "tool_calls": [{"name": "invoke_subagent", "args": {"Task": "\"Check it.\""}}]})
        .to_string(),
        json!({"step_index": 6, "source": "MODEL", "type": "INVOKE_SUBAGENT", "status": "DONE",
               "created_at": t[6], "content": "Sub-agent checked it."})
        .to_string(),
    ]
}

/// A synthetic AntiGravity conversation (database and layout from
/// `common/agy_fixture.rs`) whose full transcript is [`agy_lines`].
fn agy_fixture(root: &Path) -> (agy_fixture::AgyConversation, PathBuf) {
    let workspace = root.join("agy-work");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let home = agy_fixture::AgyHome::create(root).expect("agy home");
    let conversation = home
        .add_conversation(
            agy_fixture::AgyConversationSpec::new()
                .with_workspace_paths(vec![workspace.clone()])
                .without_truncated_transcript()
                .without_live_state(),
        )
        .expect("agy conversation");
    write_lines(&conversation.transcript_full_path, &agy_lines());
    let workspace = std::fs::canonicalize(&workspace).unwrap_or(workspace);
    (conversation, workspace)
}

#[tokio::test]
async fn antigravity_session_imports_faithfully() {
    let mut log = FailureLog::new(SUITE, "antigravity_session_imports_faithfully");
    let temp = TempDir::new().expect("temp dir");
    let (conversation, workspace) = agy_fixture(temp.path());
    let transcript = conversation.transcript_full_path.clone();
    let id = conversation.conversation_id.to_string();
    let output = temp.path().join("out/agy.ahr");

    let result = import(
        &mut log,
        &transcript,
        SessionFileAgent::AntiGravity,
        &output,
    )
    .await;

    let provenance = &result.provenance;
    assert_eq!(provenance.agent, SessionFileAgent::AntiGravity);
    assert_eq!(provenance.native_session_id, id);
    assert_eq!(provenance.native_path, transcript);
    assert_eq!(provenance.origin_host, ORIGIN_HOST);
    assert_eq!(provenance.converter_version, CONVERTER_VERSION);
    assert_eq!(
        provenance.cwd.as_deref().map(Path::new),
        Some(workspace.as_path()),
        "the workspace comes from the conversation database"
    );
    // The transcript records no version, model or branch.
    assert_eq!(provenance.agent_version, None);
    assert_eq!(provenance.model, None);
    assert_eq!(provenance.git_branch, None);
    assert_eq!(provenance.parent_native_session_id, None);
    assert!(
        result.sub_agents.is_empty(),
        "agy writes no sub-agent transcript"
    );

    let frames = read_frames(&output);
    assert_frame_contract(&mut log, &output, &frames);
    assert_native_timestamps(&frames, AGY_TIMES);
    assert_header(&frames, "antigravity", &transcript, &id);
    assert_carried_raw(&frames, &agy_lines()[4], "FSA_SYNTHETIC_FUTURE_STEP");
    assert_url_in_tool_result(&frames, AGY_URL);
    // The flattened sub-agent stays in the parent, as a call and its result.
    assert!(tool_outputs(&frames).iter().any(|output| output == "Sub-agent checked it."));
    assert!(
        frames.iter().any(|frame| frame.payload["type"] == "tool_use"
            && frame.payload["tool_name"] == "invoke_subagent")
    );
    // Scaffolding is kept raw, not dropped.
    assert!(
        frames.iter().any(|frame| frame.is_record("native")
            && frame.payload["message"] == agy_lines()[0].as_str())
    );
}

// ---------------------------------------------------------------------------
// The other formats: every record kept
// ---------------------------------------------------------------------------
//
// Gemini, Qwen, Copilot, Grok and Goose sessions are JSONL files; Goose's
// `sessions.db`, OpenCode's `opencode.db` and `storage/` tree and an
// AntiGravity trajectory store hold sessions as records of a store. Each
// fixture has a conversation with a PR URL in a tool result, a record the
// agent writes that maps to no event, and a record of a type no converter
// knows. Both must be carried raw (§3 "Upload format"), never dropped as the
// session watchers drop them.

/// What one of the other formats must import as.
struct Expected<'a> {
    agent: SessionFileAgent,
    native_session_id: &'a str,
    cwd: Option<&'a str>,
    agent_version: Option<&'a str>,
    git_branch: Option<&'a str>,
    model: Option<&'a str>,
    parent: Option<&'a str>,
    /// Every native timestamp; the first is the session's first.
    times: &'a [&'a str],
    url: &'a str,
    /// `(native type, marker)` of the record no converter knows.
    unknown: (&'a str, &'a str),
    /// `(native type, marker)` of a known record that maps to no event.
    no_event: (&'a str, &'a str),
    mode: ConversionMode,
}

/// The one raw frame of native type `native_type` whose record contains
/// `marker`, with reason `reason`.
fn assert_raw_record(frames: &[Frame], native_type: &str, marker: &str, reason: &str) {
    let raw: Vec<&Frame> = frames
        .iter()
        .filter(|frame| {
            frame.is_record("native")
                && frame.payload["message"]
                    .as_str()
                    .is_some_and(|message| message.contains(marker))
        })
        .collect();
    assert_eq!(
        raw.len(),
        1,
        "the {native_type} record ({marker}) is carried raw once"
    );
    let extension = raw[0].extension().expect("raw record extension");
    assert_eq!(
        extension["native_type"], native_type,
        "{marker}: native type"
    );
    assert_eq!(extension["reason"], reason, "{marker}: reason");
    assert_eq!(raw[0].payload["type"], "log");
}

async fn assert_imports_faithfully(
    log: &mut FailureLog,
    input: &Path,
    output: &Path,
    expected: &Expected<'_>,
) -> Vec<Frame> {
    let result = import(log, input, expected.agent, output).await;
    let provenance = &result.provenance;
    assert_eq!(provenance.agent, expected.agent);
    assert_eq!(provenance.native_session_id, expected.native_session_id);
    assert_eq!(provenance.native_path, input);
    assert_eq!(provenance.origin_host, ORIGIN_HOST);
    assert_eq!(provenance.converter_version, CONVERTER_VERSION);
    assert_eq!(provenance.cwd.as_deref(), expected.cwd, "cwd");
    assert_eq!(
        provenance.agent_version.as_deref(),
        expected.agent_version,
        "agent version"
    );
    assert_eq!(
        provenance.git_branch.as_deref(),
        expected.git_branch,
        "git branch"
    );
    assert_eq!(provenance.model.as_deref(), expected.model, "model");
    assert_eq!(
        provenance.parent_native_session_id.as_deref(),
        expected.parent,
        "parent"
    );
    assert_eq!(result.mode, expected.mode);
    assert_eq!(result.prefix_stable, expected.mode == ConversionMode::Lines);

    let frames = read_frames(output);
    assert_frame_contract(log, output, &frames);
    assert_native_timestamps(&frames, expected.times);
    let header = frames[0].extension().expect("frame 1 is the session information");
    assert_eq!(header["record"], "session_info");
    assert_eq!(header["converter_version"], json!(CONVERTER_VERSION));
    assert_eq!(header["agent"], expected.agent.as_str());
    assert_eq!(header["native_path"], input.to_string_lossy().as_ref());
    assert!(
        session_info(&frames)
            .iter()
            .any(|info| info["native_session_id"] == expected.native_session_id),
        "the AHR names the native session"
    );
    assert_url_in_tool_result(&frames, expected.url);
    let (unknown_type, unknown_marker) = expected.unknown;
    assert_raw_record(&frames, unknown_type, unknown_marker, "not_understood");
    let (no_event_type, no_event_marker) = expected.no_event;
    assert_raw_record(&frames, no_event_type, no_event_marker, "no_session_event");
    assert!(
        frames.iter().any(|frame| frame.payload["type"] == "user_input"),
        "the user turn is mapped"
    );
    assert!(
        frames.iter().any(|frame| frame.payload["type"] == "tool_use"),
        "the call is mapped"
    );
    frames
}

fn secs(text: &str) -> i64 {
    ts(text).timestamp()
}

fn millis(text: &str) -> i64 {
    ts(text).timestamp_millis()
}

const OTHER_URL: &str = "https://github.com/example-org/example-repo/pull/7171";
const OTHER_TIMES: &[&str] = &[
    "2026-01-05T06:00:00Z",
    "2026-01-05T06:00:01Z",
    "2026-01-05T06:00:02Z",
    "2026-01-05T06:00:03Z",
    "2026-01-05T06:00:04Z",
    "2026-01-05T06:00:05Z",
    "2026-01-05T06:00:06Z",
];

const GEMINI_SESSION: &str = "0c000000-0000-4000-8000-000000000001";

fn gemini_lines() -> Vec<String> {
    let t = OTHER_TIMES;
    [
        json!({"sessionId": GEMINI_SESSION, "projectHash": "synthetic", "startTime": t[0],
               "lastUpdated": t[4]}),
        json!({"id": "m1", "type": "user", "content": "Open the PR.", "timestamp": t[1]}),
        json!({"id": "m2", "type": "gemini", "content": "Opening.", "model": "gemini-synthetic",
               "toolCalls": [{"id": "c1", "name": "run_shell_command",
                              "args": {"command": "gh pr create --body 'A synthetic PR body sentence.'"},
                              "result": OTHER_URL, "status": "success", "timestamp": t[2]}],
               "timestamp": t[2]}),
        json!({"id": "m3", "type": "info", "content": "GEMINI-INFO-MARKER", "timestamp": t[3]}),
        // A record of a shape Gemini CLI does not write (a message of an
        // unknown `type` is a notice to the reader, FSA2).
        json!({"type": "fsa_synthetic_future", "content": "UNKNOWN-GEMINI-RECORD",
               "timestamp": t[4]}),
    ]
    .iter()
    .map(Value::to_string)
    .collect()
}

fn gemini_path(root: &Path) -> PathBuf {
    root.join(".gemini/tmp/synthetic/chats/session-2026-01-05T06-00-0c000000.jsonl")
}

#[tokio::test]
async fn gemini_session_keeps_every_record() {
    let mut log = FailureLog::new(SUITE, "gemini_session_keeps_every_record");
    let temp = TempDir::new().expect("temp dir");
    let input = gemini_path(temp.path());
    write_lines(&input, &gemini_lines());
    let frames = assert_imports_faithfully(
        &mut log,
        &input,
        &temp.path().join("out/gemini.ahr"),
        &Expected {
            agent: SessionFileAgent::Gemini,
            native_session_id: GEMINI_SESSION,
            cwd: None,
            agent_version: None,
            git_branch: None,
            model: Some("gemini-synthetic"),
            parent: None,
            times: &OTHER_TIMES[..5],
            url: OTHER_URL,
            unknown: ("fsa_synthetic_future", "UNKNOWN-GEMINI-RECORD"),
            no_event: ("info", "GEMINI-INFO-MARKER"),
            mode: ConversionMode::Lines,
        },
    )
    .await;
    assert_carried_raw(&frames, &gemini_lines()[4], "fsa_synthetic_future");
}

const QWEN_SESSION: &str = "0c000000-0000-4000-8000-000000000002";

fn qwen_lines() -> Vec<String> {
    let t = OTHER_TIMES;
    let record = |time: &str, kind: &str, extra: Value| {
        let mut record = json!({"uuid": format!("q-{time}"), "parentUuid": null,
            "sessionId": QWEN_SESSION, "timestamp": time, "type": kind,
            "cwd": "/synthetic/qwen-work", "version": "0.99.0", "gitBranch": "qwen-branch"});
        for (key, value) in extra.as_object().expect("object") {
            record[key] = value.clone();
        }
        record.to_string()
    };
    vec![
        record(
            t[0],
            "user",
            json!({"message": {"role": "user", "parts": [{"text": "Open the PR."}]}}),
        ),
        record(
            t[1],
            "assistant",
            json!({"model": "qwen-synthetic", "message": {"role": "model", "parts": [
            {"text": "Opening."},
            {"functionCall": {"id": "f1", "name": "run_shell_command",
                              "args": {"command": "gh pr create"}}}]}}),
        ),
        record(
            t[2],
            "tool_result",
            json!({"message": {"role": "user", "parts": [
            {"functionResponse": {"id": "f1", "name": "run_shell_command",
                                  "response": {"output": OTHER_URL}}}]}}),
        ),
        record(t[3], "system", json!({"subtype": "QWEN-SYSTEM-MARKER"})),
        record(
            t[4],
            "fsa_synthetic_future",
            json!({"marker": "UNKNOWN-QWEN-RECORD"}),
        ),
    ]
}

fn qwen_path(root: &Path) -> PathBuf {
    root.join(format!(
        ".qwen/projects/-synthetic-qwen-work/chats/{QWEN_SESSION}.jsonl"
    ))
}

#[tokio::test]
async fn qwen_session_keeps_every_record() {
    let mut log = FailureLog::new(SUITE, "qwen_session_keeps_every_record");
    let temp = TempDir::new().expect("temp dir");
    let input = qwen_path(temp.path());
    write_lines(&input, &qwen_lines());
    let frames = assert_imports_faithfully(
        &mut log,
        &input,
        &temp.path().join("out/qwen.ahr"),
        &Expected {
            agent: SessionFileAgent::Qwen,
            native_session_id: QWEN_SESSION,
            cwd: Some("/synthetic/qwen-work"),
            agent_version: Some("0.99.0"),
            git_branch: Some("qwen-branch"),
            model: Some("qwen-synthetic"),
            parent: None,
            times: &OTHER_TIMES[..5],
            url: OTHER_URL,
            unknown: ("fsa_synthetic_future", "UNKNOWN-QWEN-RECORD"),
            no_event: ("system", "QWEN-SYSTEM-MARKER"),
            mode: ConversionMode::Lines,
        },
    )
    .await;
    assert_carried_raw(&frames, &qwen_lines()[4], "fsa_synthetic_future");
}

const COPILOT_SESSION: &str = "0c000000-0000-4000-8000-000000000003";

fn copilot_lines() -> Vec<String> {
    let t = OTHER_TIMES;
    let event = |index: usize, kind: &str, data: Value| {
        json!({"type": kind, "id": format!("0c000000-0000-4000-8000-0000000001{index:02}"),
               "timestamp": t[index],
               "parentId": if index == 0 { Value::Null } else {
                   json!(format!("0c000000-0000-4000-8000-0000000001{:02}", index - 1)) },
               "data": data})
        .to_string()
    };
    vec![
        event(
            0,
            "session.start",
            json!({"sessionId": COPILOT_SESSION, "version": 1,
            "producer": "copilot-agent", "copilotVersion": "9.9.9", "startTime": t[0],
            "context": {"cwd": "/synthetic/copilot-work", "branch": "copilot-branch"}}),
        ),
        event(1, "user.message", json!({"content": "Open the PR."})),
        event(
            2,
            "tool.execution_start",
            json!({"toolCallId": "tc1", "toolName": "bash",
            "arguments": {"command": "gh pr create"}}),
        ),
        event(
            3,
            "tool.execution_complete",
            json!({"toolCallId": "tc1", "success": true,
            "result": {"content": OTHER_URL}}),
        ),
        event(
            4,
            "fsa.synthetic_future",
            json!({"marker": "UNKNOWN-COPILOT-RECORD"}),
        ),
    ]
}

#[tokio::test]
async fn copilot_session_keeps_every_record() {
    let mut log = FailureLog::new(SUITE, "copilot_session_keeps_every_record");
    let temp = TempDir::new().expect("temp dir");
    let input = temp.path().join(format!(
        ".copilot/session-state/{COPILOT_SESSION}/events.jsonl"
    ));
    write_lines(&input, &copilot_lines());
    let result = import(
        &mut log,
        &input,
        SessionFileAgent::Copilot,
        &temp.path().join("out/copilot.ahr"),
    )
    .await;
    let provenance = &result.provenance;
    assert_eq!(provenance.native_session_id, COPILOT_SESSION);
    assert_eq!(provenance.cwd.as_deref(), Some("/synthetic/copilot-work"));
    assert_eq!(provenance.agent_version.as_deref(), Some("9.9.9"));
    assert_eq!(provenance.git_branch.as_deref(), Some("copilot-branch"));
    assert_eq!(result.mode, ConversionMode::Lines);
    let frames = read_frames(&result.output);
    assert_frame_contract(&mut log, &result.output, &frames);
    assert_native_timestamps(&frames, &OTHER_TIMES[..5]);
    assert_url_in_tool_result(&frames, OTHER_URL);
    // Copilot's parser cannot tell a lifecycle record from an unknown one,
    // so both are carried raw as not understood.
    assert_carried_raw(&frames, &copilot_lines()[4], "fsa.synthetic_future");
    // The session header maps to no event and is kept as well.
    assert_raw_record(
        &frames,
        "session.start",
        COPILOT_SESSION,
        "no_session_event",
    );
}

const GROK_SESSION: &str = "0c000000-0000-4000-8000-000000000004";

fn grok_lines() -> Vec<String> {
    [
        json!({"type": "system", "content": "GROK-SYSTEM-MARKER"}),
        json!({"type": "user", "content": [{"type": "text", "text": "Open the PR."}]}),
        json!({"type": "assistant", "content": "Opening.", "model_id": "grok-synthetic",
               "tool_calls": [{"id": "t1", "name": "bash",
                               "arguments": "{\"command\":\"gh pr create\"}"}]}),
        json!({"type": "tool_result", "tool_call_id": "t1", "content": OTHER_URL}),
        json!({"type": "fsa_synthetic_future", "marker": "UNKNOWN-GROK-RECORD"}),
    ]
    .iter()
    .map(Value::to_string)
    .collect()
}

#[tokio::test]
async fn grok_session_keeps_every_record() {
    let mut log = FailureLog::new(SUITE, "grok_session_keeps_every_record");
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join(format!(
        ".grok/sessions/%2Fsynthetic%2Fgrok-work/{GROK_SESSION}"
    ));
    let input = dir.join("chat_history.jsonl");
    write_lines(&input, &grok_lines());
    // The records carry no timestamps; the session's summary has its start.
    std::fs::write(
        dir.join("summary.json"),
        json!({"info": {"id": GROK_SESSION, "cwd": "/synthetic/grok-work"},
               "created_at": OTHER_TIMES[0], "current_model_id": "grok-synthetic"})
        .to_string(),
    )
    .expect("write summary");
    let frames = assert_imports_faithfully(
        &mut log,
        &input,
        &temp.path().join("out/grok.ahr"),
        &Expected {
            agent: SessionFileAgent::Grok,
            native_session_id: GROK_SESSION,
            cwd: Some("/synthetic/grok-work"),
            agent_version: None,
            git_branch: None,
            model: Some("grok-synthetic"),
            parent: None,
            times: &OTHER_TIMES[..1],
            url: OTHER_URL,
            unknown: ("fsa_synthetic_future", "UNKNOWN-GROK-RECORD"),
            no_event: ("system", "GROK-SYSTEM-MARKER"),
            mode: ConversionMode::Lines,
        },
    )
    .await;
    assert_carried_raw(&frames, &grok_lines()[4], "fsa_synthetic_future");
}

const GOOSE_SESSION: &str = "20260105_1";

fn goose_jsonl_lines() -> Vec<String> {
    let s = |index: usize| secs(OTHER_TIMES[index]) as f64;
    [
        json!({"working_dir": "/synthetic/goose-work", "description": "synthetic",
               "message_count": 3, "total_tokens": 1, "model": "goose-synthetic",
               "provider": "synthetic", "session_id": GOOSE_SESSION, "created": s(0)}),
        json!({"role": "user", "content": [{"type": "text", "text": "Open the PR."}],
               "created": s(1)}),
        // The reader converts the text and the call, and projects a block
        // of a type it does not model to nothing.
        json!({"role": "assistant", "content": [
                  {"type": "text", "text": "Opening."},
                  {"type": "fsaSyntheticPart", "marker": "GOOSE-PARTIAL-MARKER"},
                  {"type": "toolRequest", "id": "g1", "tool_name": "developer__shell",
                   "arguments": {"command": "gh pr create"}}],
               "created": s(2)}),
        json!({"role": "assistant", "content": [
                  {"type": "toolResponse", "id": "g1", "tool_name": "developer__shell",
                   "content": OTHER_URL}],
               "created": s(3)}),
        json!({"role": "assistant", "content": [{"type": "fsaSyntheticFuture",
               "marker": "UNKNOWN-GOOSE-RECORD"}], "created": s(4)}),
    ]
    .iter()
    .map(Value::to_string)
    .collect()
}

#[tokio::test]
async fn goose_jsonl_session_keeps_every_record() {
    let mut log = FailureLog::new(SUITE, "goose_jsonl_session_keeps_every_record");
    let temp = TempDir::new().expect("temp dir");
    let input = temp.path().join(".local/share/goose/sessions/20260105_060000.jsonl");
    write_lines(&input, &goose_jsonl_lines());
    let result = import(
        &mut log,
        &input,
        SessionFileAgent::Goose,
        &temp.path().join("out/goose.ahr"),
    )
    .await;
    let provenance = &result.provenance;
    assert_eq!(provenance.native_session_id, GOOSE_SESSION);
    assert_eq!(provenance.cwd.as_deref(), Some("/synthetic/goose-work"));
    assert_eq!(provenance.model.as_deref(), Some("goose-synthetic"));
    let frames = read_frames(&result.output);
    assert_frame_contract(&mut log, &result.output, &frames);
    assert_native_timestamps(&frames, &OTHER_TIMES[..5]);
    assert_url_in_tool_result(&frames, OTHER_URL);
    // Goose records name no type: each is found by its verbatim line.
    assert_line_raw(&frames, &goose_jsonl_lines()[4], "not_understood");
    assert_line_raw(&frames, &goose_jsonl_lines()[2], "partially_mapped");
    assert_line_raw(&frames, &goose_jsonl_lines()[0], "no_session_event");
}

/// The one raw frame whose record is `line` verbatim, with reason `reason`.
fn assert_line_raw(frames: &[Frame], line: &str, reason: &str) {
    let raw: Vec<&Frame> = frames
        .iter()
        .filter(|frame| frame.is_record("native") && frame.payload["message"] == line)
        .collect();
    assert_eq!(raw.len(), 1, "the record is carried raw once: {line}");
    assert_eq!(
        raw[0].extension().expect("extension")["reason"],
        reason,
        "{line}"
    );
}

#[tokio::test]
async fn goose_store_session_keeps_every_record() {
    let mut log = FailureLog::new(SUITE, "goose_store_session_keeps_every_record");
    let temp = TempDir::new().expect("temp dir");
    let input = temp.path().join(".local/share/goose/sessions/sessions.db");
    std::fs::create_dir_all(input.parent().expect("parent")).expect("store dir");
    let conn = rusqlite::Connection::open(&input).expect("create sessions.db");
    conn.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, working_dir TEXT NOT NULL, \
             description TEXT, created_at TEXT, updated_at TEXT); \
         CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, \
             role TEXT NOT NULL, content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL);",
    )
    .expect("schema");
    conn.execute(
        "INSERT INTO sessions VALUES (?1, '/synthetic/goose-work', 'synthetic', ?2, ?2)",
        rusqlite::params![GOOSE_SESSION, OTHER_TIMES[0]],
    )
    .expect("session row");
    let blocks = [
        ("user", json!([{"type": "text", "text": "Open the PR."}])),
        (
            "assistant",
            json!([
            {"type": "text", "text": "Opening."},
            {"type": "toolRequest", "id": "g1", "toolCall": {"status": "success",
             "value": {"name": "developer__shell", "arguments": {"command": "gh pr create"}}}}]),
        ),
        (
            "user",
            json!([{"type": "toolResponse", "id": "g1", "toolResult": {"status": "success",
             "value": {"content": [{"type": "text", "text": OTHER_URL}], "isError": false}}}]),
        ),
        // goose's own per-turn orientation row: known, maps to nothing.
        (
            "user",
            json!([{"type": "text",
             "text": "<turn-context>GOOSE-TURN-CONTEXT-MARKER</turn-context>"}]),
        ),
        (
            "assistant",
            json!([{"type": "fsaSyntheticFuture", "marker": "UNKNOWN-GOOSE-BLOCK"}]),
        ),
    ];
    for (index, (role, content)) in blocks.iter().enumerate() {
        conn.execute(
            "INSERT INTO messages (session_id, role, content_json, created_timestamp) \
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                GOOSE_SESSION,
                role,
                content.to_string(),
                secs(OTHER_TIMES[index + 1])
            ],
        )
        .expect("message row");
    }
    drop(conn);
    assert_imports_faithfully(
        &mut log,
        &input,
        &temp.path().join("out/goose-store.ahr"),
        &Expected {
            agent: SessionFileAgent::Goose,
            native_session_id: GOOSE_SESSION,
            cwd: Some("/synthetic/goose-work"),
            agent_version: None,
            git_branch: None,
            model: None,
            parent: None,
            times: &OTHER_TIMES[..6],
            url: OTHER_URL,
            unknown: ("goose_message", "UNKNOWN-GOOSE-BLOCK"),
            no_event: ("goose_message", "GOOSE-TURN-CONTEXT-MARKER"),
            mode: ConversionMode::StoreRecords,
        },
    )
    .await;
}

const OPENCODE_PARENT: &str = "ses_0c000000parent";
const OPENCODE_SESSION: &str = "ses_0c000000child";

/// One OpenCode message: `(message id, message document, [(part id, part
/// document)])`.
type OpenCodeMessage = (&'static str, Value, Vec<(&'static str, Value)>);

/// An OpenCode session's messages and their parts.
fn opencode_messages() -> Vec<OpenCodeMessage> {
    let t = |index: usize| millis(OTHER_TIMES[index]);
    vec![
        (
            "msg_01",
            json!({"id": "msg_01", "sessionID": OPENCODE_SESSION, "role": "user",
                   "time": {"created": t(1)}}),
            vec![(
                "prt_01",
                json!({"id": "prt_01", "messageID": "msg_01", "type": "text",
                                   "text": "Open the PR.", "time": {"start": t(1), "end": t(1)}}),
            )],
        ),
        (
            "msg_02",
            json!({"id": "msg_02", "sessionID": OPENCODE_SESSION, "role": "assistant",
                   "modelID": "opencode-synthetic", "path": {"cwd": "/synthetic/opencode-work"},
                   "time": {"created": t(2)}}),
            vec![
                (
                    "prt_02",
                    json!({"id": "prt_02", "messageID": "msg_02", "type": "step-start",
                                  "snapshot": "OPENCODE-STEP-MARKER", "time": {"start": t(2)}}),
                ),
                (
                    "prt_03",
                    json!({"id": "prt_03", "messageID": "msg_02", "type": "tool",
                                  "callID": "call_1", "tool": "bash",
                                  "state": {"status": "completed",
                                            "input": {"command": "gh pr create"},
                                            "output": OTHER_URL,
                                            "time": {"start": t(3), "end": t(3)}}}),
                ),
                (
                    "prt_04",
                    json!({"id": "prt_04", "messageID": "msg_02",
                                  "type": "fsa-synthetic-future",
                                  "marker": "UNKNOWN-OPENCODE-PART", "time": {"start": t(4)}}),
                ),
            ],
        ),
    ]
}

fn opencode_expected(mode: ConversionMode, parent: Option<&'static str>) -> Expected<'static> {
    Expected {
        agent: SessionFileAgent::Opencode,
        native_session_id: OPENCODE_SESSION,
        cwd: Some("/synthetic/opencode-work"),
        agent_version: Some("1.99.0"),
        git_branch: None,
        model: Some("opencode-synthetic"),
        parent,
        times: &OTHER_TIMES[..5],
        url: OTHER_URL,
        unknown: ("opencode_part", "UNKNOWN-OPENCODE-PART"),
        no_event: ("opencode_part", "OPENCODE-STEP-MARKER"),
        mode,
    }
}

#[tokio::test]
async fn opencode_store_session_keeps_every_record_and_its_parent() {
    let mut log = FailureLog::new(SUITE, "opencode_store_session_keeps_every_record");
    let temp = TempDir::new().expect("temp dir");
    let input = temp.path().join(".local/share/opencode/opencode.db");
    std::fs::create_dir_all(input.parent().expect("parent")).expect("store dir");
    let conn = rusqlite::Connection::open(&input).expect("create opencode.db");
    conn.execute_batch(
        "CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, \
             directory TEXT, title TEXT, version TEXT, time_created INTEGER NOT NULL, \
             time_updated INTEGER NOT NULL); \
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
             time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL); \
         CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL, \
             session_id TEXT NOT NULL, time_created INTEGER NOT NULL, \
             time_updated INTEGER NOT NULL, data TEXT NOT NULL);",
    )
    .expect("schema");
    let start = millis(OTHER_TIMES[0]);
    // The parent session, and the sub-agent session it spawned (the most
    // recently updated, which the import reads).
    for (id, parent, updated) in [
        (OPENCODE_PARENT, None, start),
        (OPENCODE_SESSION, Some(OPENCODE_PARENT), start + 1),
    ] {
        conn.execute(
            "INSERT INTO session VALUES (?1, 'project', ?2, '/synthetic/opencode-work', \
             'synthetic', '1.99.0', ?3, ?4)",
            rusqlite::params![id, parent, start, updated],
        )
        .expect("session row");
    }
    for (message_id, message, parts) in opencode_messages() {
        let created = message["time"]["created"].as_i64().expect("created");
        conn.execute(
            "INSERT INTO message VALUES (?1, ?2, ?3, ?3, ?4)",
            rusqlite::params![message_id, OPENCODE_SESSION, created, message.to_string()],
        )
        .expect("message row");
        for (part_id, part) in parts {
            conn.execute(
                "INSERT INTO part VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
                rusqlite::params![
                    part_id,
                    message_id,
                    OPENCODE_SESSION,
                    created,
                    part.to_string()
                ],
            )
            .expect("part row");
        }
    }
    drop(conn);
    let frames = assert_imports_faithfully(
        &mut log,
        &input,
        &temp.path().join("out/opencode-store.ahr"),
        &opencode_expected(ConversionMode::StoreRecords, Some(OPENCODE_PARENT)),
    )
    .await;
    let result = frames
        .iter()
        .find(|frame| frame.payload["type"] == "tool_result")
        .expect("tool result");
    assert_eq!(
        result.payload["tool_name"], "bash",
        "the result pairs with its call"
    );
    // The message rows map to no event and are kept too.
    assert_raw_record(
        &frames,
        "opencode_message",
        "opencode-synthetic",
        "no_session_event",
    );
}

#[tokio::test]
async fn opencode_storage_session_keeps_every_record() {
    let mut log = FailureLog::new(SUITE, "opencode_storage_session_keeps_every_record");
    let temp = TempDir::new().expect("temp dir");
    let storage = temp.path().join(".local/share/opencode/storage");
    let input = storage.join(format!("session/project/{OPENCODE_SESSION}.json"));
    let write = |path: PathBuf, text: String| {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("storage dir");
        std::fs::write(path, text).expect("write storage file");
    };
    write(
        input.clone(),
        json!({"id": OPENCODE_SESSION, "version": "1.99.0", "projectID": "project",
               "directory": "/synthetic/opencode-work", "title": "synthetic",
               "time": {"created": millis(OTHER_TIMES[0]), "updated": millis(OTHER_TIMES[0])}})
        .to_string(),
    );
    for (message_id, message, parts) in opencode_messages() {
        write(
            storage.join(format!("message/{OPENCODE_SESSION}/{message_id}.json")),
            message.to_string(),
        );
        for (part_id, part) in parts {
            write(
                storage.join(format!("part/{message_id}/{part_id}.json")),
                part.to_string(),
            );
        }
    }
    // A part file that is not JSON is a record too.
    write(
        storage.join("part/msg_02/prt_05.json"),
        "OPENCODE-TORN-FILE".to_string(),
    );
    let frames = assert_imports_faithfully(
        &mut log,
        &input,
        &temp.path().join("out/opencode-storage.ahr"),
        &opencode_expected(ConversionMode::StoreRecords, None),
    )
    .await;
    assert_raw_record(
        &frames,
        "opencode_part",
        "OPENCODE-TORN-FILE",
        "not_understood",
    );
}

#[tokio::test]
async fn antigravity_store_session_keeps_every_record() {
    use ah_agents::agy_session::trajectory::fixture::{
        FixtureStep, source, status, step_type, write_database,
    };
    let mut log = FailureLog::new(SUITE, "antigravity_store_session_keeps_every_record");
    let temp = TempDir::new().expect("temp dir");
    let id = "0c000000-0000-4000-8000-000000000005";
    let input = temp.path().join(format!(".gemini/antigravity-cli/conversations/{id}.db"));
    let s = |text: &str| text.to_string();
    let call = (
        s("call-1"),
        s("run_command"),
        s(r#"{"CommandLine":"gh pr create"}"#),
    );
    write_database(
        &input,
        id,
        &[
            FixtureStep {
                step_type: step_type::USER_INPUT,
                status: status::DONE,
                source: source::USER_EXPLICIT,
                created_at: secs(OTHER_TIMES[0]),
                user_query: Some(s("Open the PR.")),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::PLANNER_RESPONSE,
                status: status::DONE,
                source: source::MODEL,
                created_at: secs(OTHER_TIMES[1]),
                planner: Some((s("Opening."), s(""), vec![call.clone()])),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::RUN_COMMAND,
                status: status::DONE,
                source: source::MODEL,
                created_at: secs(OTHER_TIMES[2]),
                answers: Some(call),
                run_command: Some((s("gh pr create"), s(OTHER_URL), 0)),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::CONVERSATION_HISTORY,
                status: status::DONE,
                source: source::SYSTEM,
                created_at: secs(OTHER_TIMES[3]),
                conversation_history: Some(s("AGY-HISTORY-MARKER")),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: 9_999,
                status: status::DONE,
                source: source::MODEL,
                created_at: secs(OTHER_TIMES[4]),
                generic: Some(s("UNKNOWN-AGY-STEP")),
                ..FixtureStep::default()
            },
        ],
    );
    assert_imports_faithfully(
        &mut log,
        &input,
        &temp.path().join("out/agy-store.ahr"),
        &Expected {
            agent: SessionFileAgent::AntiGravity,
            native_session_id: id,
            cwd: None,
            agent_version: None,
            git_branch: None,
            model: None,
            parent: None,
            times: &OTHER_TIMES[..5],
            url: OTHER_URL,
            unknown: ("STEP_TYPE_9999", "UNKNOWN-AGY-STEP"),
            no_event: ("CONVERSATION_HISTORY", "AGY-HISTORY-MARKER"),
            mode: ConversionMode::StoreRecords,
        },
    )
    .await;
}

// ---------------------------------------------------------------------------
// FSA8: sessions with nothing to import
// ---------------------------------------------------------------------------
//
// The FSA8 dry run over a real host reported 1,872 sessions `unconvertible`:
// 1,863 Codex rollouts, 7 Claude Code transcripts, 1 Muse session and 1
// AntiGravity trajectory store. Each held only records its agent writes for a
// session that never got a prompt, or (AntiGravity) a trajectory with no
// step. Native-Session-Migration.md R2 calls that an empty session: nothing
// to import, and no failure. The fixtures below are each class's structural
// signature, with synthetic content.

/// The conversion of `input` is refused as an [`EmptySession`] of `agent`
/// with `records` native records.
async fn assert_empty_session(
    log: &mut FailureLog,
    input: &Path,
    agent: SessionFileAgent,
    records: u64,
) {
    let error = convert_native_session(input, &options(agent))
        .await
        .expect_err("a session with nothing to import converts to nothing");
    log.note(&format!("{}: {error:#}", agent.as_str()));
    let empty = error.downcast_ref::<EmptySession>().unwrap_or_else(|| {
        panic!(
            "an empty {} session, not a refusal: {error:#}",
            agent.as_str()
        )
    });
    assert_eq!(empty.agent, agent);
    assert_eq!(empty.path, input);
    assert_eq!(empty.native_records, records);
}

/// The conversion of `input` is refused, and not as an empty session: its
/// records are not all ones the agent is known to write.
async fn assert_refused_as_unknown(log: &mut FailureLog, input: &Path, agent: SessionFileAgent) {
    let error = convert_native_session(input, &options(agent))
        .await
        .expect_err("a file of records the agent does not write is refused");
    log.note(&format!("{} (refused): {error:#}", agent.as_str()));
    assert!(error.downcast_ref::<EmptySession>().is_none(), "{error:#}");
    assert!(
        format!("{error:#}").contains("is this the right file"),
        "{error:#}"
    );
}

/// The three records of the Codex class: `session_meta` (`cli_version`
/// 0.0.0, a build from source), then the injected `# AGENTS.md
/// instructions` and `<environment_context>` messages, neither a prompt.
fn codex_no_prompt_lines() -> Vec<String> {
    let t = CODEX_TIMES;
    let injected = |time: &str, text: &str| {
        json!({"timestamp": time, "type": "response_item",
               "payload": {"type": "message", "role": "user",
                           "content": [{"type": "input_text", "text": text}]}})
        .to_string()
    };
    vec![
        codex_meta(
            t[0],
            CODEX_SESSION,
            json!({"cli_version": "0.0.0", "source": "unknown", "instructions": "base"}),
        ),
        injected(
            t[1],
            "# AGENTS.md instructions for /synthetic/codex-work\n\n<INSTRUCTIONS>\nBe brief.\n</INSTRUCTIONS>",
        ),
        injected(
            t[2],
            "<environment_context>\n  <cwd>/synthetic/codex-work</cwd>\n  <shell>bash</shell>\n</environment_context>",
        ),
    ]
}

#[tokio::test]
async fn fsa8_codex_session_without_a_prompt_is_an_empty_session() {
    let mut log = FailureLog::new(SUITE, "fsa8_codex_session_without_a_prompt");
    let temp = TempDir::new().expect("temp dir");
    let input = codex_rollout(temp.path(), CODEX_SESSION);

    write_lines(&input, &codex_no_prompt_lines());
    assert_empty_session(&mut log, &input, SessionFileAgent::Codex, 3).await;

    // A record Codex carries raw by design (a turn boundary) keeps it empty.
    let mut lines = codex_no_prompt_lines();
    lines.push(
        json!({"timestamp": CODEX_TIMES[3], "type": "event_msg",
               "payload": {"type": "task_complete", "last_agent_message": null}})
        .to_string(),
    );
    write_lines(&input, &lines);
    assert_empty_session(&mut log, &input, SessionFileAgent::Codex, 4).await;

    // A record of a type Codex is not known to write makes it suspect again.
    let mut lines = codex_no_prompt_lines();
    lines.push(
        json!({"timestamp": CODEX_TIMES[3], "type": "fsa8_future_record",
               "payload": {"marker": "UNKNOWN"}})
        .to_string(),
    );
    write_lines(&input, &lines);
    assert_refused_as_unknown(&mut log, &input, SessionFileAgent::Codex).await;

    // So does a file without the `session_meta` header that names it.
    write_lines(&input, &codex_no_prompt_lines()[1..]);
    assert_refused_as_unknown(&mut log, &input, SessionFileAgent::Codex).await;

    // The control: once a prompt follows, the same session converts.
    let mut lines = codex_no_prompt_lines();
    lines.push(
        json!({"timestamp": CODEX_TIMES[3], "type": "response_item",
               "payload": {"type": "message", "role": "user",
                           "content": [{"type": "input_text", "text": "Open the PR."}]}})
        .to_string(),
    );
    write_lines(&input, &lines);
    let converted = convert_native_session(&input, &options(SessionFileAgent::Codex))
        .await
        .expect("a session with a prompt converts");
    assert_eq!(converted.stats.mapped_events, 1, "the prompt");
    assert_eq!(converted.provenance.agent_version.as_deref(), Some("0.0.0"));
}

/// No rollout that holds the user's input is an empty session, though the
/// input may project to no event: the UI copy of a prompt whose
/// `response_item` is missing, or a prompt of images only, is a prompt the
/// conversion lost, so the file is refused for a person to look at. A prompt
/// that only mentions an injected marker, or follows the injected context in
/// the same message, is a prompt and converts.
#[tokio::test]
async fn fsa8_codex_rollout_holding_user_input_is_never_empty() {
    let mut log = FailureLog::new(SUITE, "fsa8_codex_rollout_holding_user_input");
    let temp = TempDir::new().expect("temp dir");
    let input = codex_rollout(temp.path(), CODEX_SESSION);
    let with = |record: Value| {
        let mut lines = codex_no_prompt_lines();
        lines.push(record.to_string());
        lines
    };
    let user_message = |content: Value| {
        json!({"timestamp": CODEX_TIMES[3], "type": "response_item",
               "payload": {"type": "message", "role": "user", "content": content}})
    };

    // The UI copy of a prompt, without the response item it mirrors.
    write_lines(
        &input,
        &with(json!({"timestamp": CODEX_TIMES[3], "type": "event_msg",
                     "payload": {"type": "user_message", "message": "Open the PR.",
                                 "images": []}})),
    );
    assert_refused_as_unknown(&mut log, &input, SessionFileAgent::Codex).await;

    // A prompt of an image only, and its UI copy without text.
    let mut lines = with(user_message(json!([
        {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}
    ])));
    lines.push(
        json!({"timestamp": CODEX_TIMES[4], "type": "event_msg",
               "payload": {"type": "user_message", "message": "",
                           "images": ["data:image/png;base64,AAAA"]}})
        .to_string(),
    );
    write_lines(&input, &lines);
    assert_refused_as_unknown(&mut log, &input, SessionFileAgent::Codex).await;

    // Prompts that look like injected context and are not: each converts.
    for content in [
        json!([{"type": "input_text", "text": "<environment_context> what is this block?"}]),
        json!([
            {"type": "input_text",
             "text": "<environment_context>\n  <cwd>/synthetic/codex-work</cwd>\n</environment_context>"},
            {"type": "input_text", "text": "Open the PR."}
        ]),
    ] {
        write_lines(&input, &with(user_message(content.clone())));
        let converted = convert_native_session(&input, &options(SessionFileAgent::Codex))
            .await
            .unwrap_or_else(|error| panic!("{content}: a prompt converts: {error:#}"));
        assert_eq!(converted.stats.mapped_events, 1, "the prompt of {content}");
    }
}

#[tokio::test]
async fn fsa8_claude_code_transcript_of_state_records_is_an_empty_session() {
    let mut log = FailureLog::new(SUITE, "fsa8_claude_code_state_records");
    let temp = TempDir::new().expect("temp dir");
    let input = temp.path().join(format!("projects/-synthetic/{CLAUDE_SESSION}.jsonl"));
    // The class's signature: `mode`, `permission-mode`, two `system`
    // records (`informational`, `local_command`), `file-history-snapshot`,
    // two `cost-state` and `last-prompt`.
    let lines = vec![
        json!({"type": "mode", "mode": "default", "sessionId": CLAUDE_SESSION}).to_string(),
        json!({"type": "permission-mode", "permissionMode": "default",
               "sessionId": CLAUDE_SESSION})
        .to_string(),
        claude_record(
            json!({"type": "system", "subtype": "informational", "content": "note",
                             "level": "info", "isMeta": false, "uuid": "s1",
                             "timestamp": CLAUDE_TIMES[0]}),
        ),
        claude_record(json!({"type": "system", "subtype": "local_command",
                             "content": "<command-name>/model</command-name>",
                             "level": "info", "isMeta": false, "uuid": "s2",
                             "timestamp": CLAUDE_TIMES[1]})),
        json!({"type": "file-history-snapshot", "messageId": "m1", "isSnapshotUpdate": false,
               "snapshot": {"messageId": "m1", "trackedFileBackups": {},
                            "timestamp": CLAUDE_TIMES[1]}})
        .to_string(),
        json!({"type": "cost-state", "sessionId": CLAUDE_SESSION, "totalCostUSD": 0}).to_string(),
        json!({"type": "cost-state", "sessionId": CLAUDE_SESSION, "totalCostUSD": 0}).to_string(),
        json!({"type": "last-prompt", "leafUuid": "s2", "sessionId": CLAUDE_SESSION}).to_string(),
    ];
    write_lines(&input, &lines);
    assert_empty_session(&mut log, &input, SessionFileAgent::ClaudeCode, 8).await;

    let mut foreign = lines;
    foreign.push(json!({"type": "launched", "agentId": "a1"}).to_string());
    write_lines(&input, &foreign);
    assert_refused_as_unknown(&mut log, &input, SessionFileAgent::ClaudeCode).await;
}

/// FSA8 (high-mem-server, 2026-12-08): a Gemini CLI session file of its
/// metadata record alone, which Gemini CLI writes when a session starts and
/// gets no prompt, is an empty session. So is one whose only other records
/// convert to no event by design (a metadata update, a notice). A message of
/// the user or the model that converts to nothing (a prompt of an image
/// only) is input the conversion lost, never part of an empty session, and
/// so are a record of a shape Gemini CLI does not write and a file without
/// the metadata record that says it is a Gemini CLI session.
#[tokio::test]
async fn fsa8_gemini_session_of_its_metadata_record_is_an_empty_session() {
    let mut log = FailureLog::new(SUITE, "fsa8_gemini_metadata_only");
    let temp = TempDir::new().expect("temp dir");
    let input = gemini_path(temp.path());
    let t = OTHER_TIMES;
    let header = json!({"sessionId": GEMINI_SESSION, "projectHash": "synthetic",
                        "startTime": t[0], "lastUpdated": t[0]})
    .to_string();
    let with = |records: &[Value]| {
        let mut lines = vec![header.clone()];
        lines.extend(records.iter().map(Value::to_string));
        lines
    };

    write_lines(&input, &with(&[]));
    assert_empty_session(&mut log, &input, SessionFileAgent::Gemini, 1).await;

    write_lines(
        &input,
        &with(&[
            json!({"$set": {"lastUpdated": t[1]}}),
            json!({"id": "n1", "type": "info", "content": "A notice.", "timestamp": t[1]}),
        ]),
    );
    assert_empty_session(&mut log, &input, SessionFileAgent::Gemini, 3).await;

    // A prompt of an image only: a user message with no text and no call.
    write_lines(
        &input,
        &with(&[json!({"id": "m1", "type": "user", "timestamp": t[1],
                       "content": [{"inlineData": {"mimeType": "image/png", "data": "AAAA"}}]})]),
    );
    assert_refused_as_unknown(&mut log, &input, SessionFileAgent::Gemini).await;

    write_lines(
        &input,
        &with(&[json!({"type": "fsa_synthetic_future", "timestamp": t[1]})]),
    );
    assert_refused_as_unknown(&mut log, &input, SessionFileAgent::Gemini).await;

    write_lines(
        &input,
        &[
            json!({"id": "n1", "type": "info", "content": "A notice.", "timestamp": t[1]})
                .to_string(),
        ],
    );
    assert_refused_as_unknown(&mut log, &input, SessionFileAgent::Gemini).await;

    // The control: once a prompt follows, the same session converts.
    write_lines(
        &input,
        &with(&[json!({"id": "m1", "type": "user", "content": "Open the PR.", "timestamp": t[1]})]),
    );
    let converted = convert_native_session(&input, &options(SessionFileAgent::Gemini))
        .await
        .expect("a session with a prompt converts");
    assert_eq!(converted.stats.mapped_events, 1, "the prompt");
}

/// FSA8 (home-pc, 2026-12-08): a session file of no bytes at all, which an
/// agent created and never wrote (two Codex rollouts, one Goose log), has no
/// record to convert and is an empty session, as the audit already counts
/// it. A file holding only a line still being written (no newline yet) is
/// not: it is refused until the line is complete.
#[tokio::test]
async fn fsa8_a_session_file_of_no_bytes_is_an_empty_session() {
    let mut log = FailureLog::new(SUITE, "fsa8_session_file_of_no_bytes");
    let temp = TempDir::new().expect("temp dir");
    let codex = codex_rollout(temp.path(), CODEX_SESSION);
    let goose = temp.path().join(".local/share/goose/sessions/20250625_133816.jsonl");
    for (input, agent) in [
        (&codex, SessionFileAgent::Codex),
        (&goose, SessionFileAgent::Goose),
    ] {
        std::fs::create_dir_all(input.parent().expect("parent")).expect("mkdir");
        std::fs::write(input, b"").expect("write");
        assert_empty_session(&mut log, input, agent, 0).await;
    }

    let partial = codex_no_prompt_lines()[0].clone();
    std::fs::write(&codex, partial.as_bytes()).expect("write");
    let error = convert_native_session(&codex, &options(SessionFileAgent::Codex))
        .await
        .expect_err("a line still being written converts to nothing yet");
    log.note(&format!("codex (partial line): {error:#}"));
    assert!(error.downcast_ref::<EmptySession>().is_none(), "{error:#}");
}

/// A Muse record envelope (`docs/research/Muse-Session-File-Format.md`).
fn muse_record(sequence: u64, payload_type: &str, payload: Value) -> String {
    json!({"schema_version": 1, "id": format!("rec-{sequence}"), "sequence": sequence,
           "record_type": "event", "payload_type": payload_type, "payload_schema_version": 1,
           "payload": payload, "durability": "durable", "causation_id": null,
           "recorded_at": 1_790_000_000_000_u64 + sequence,
           "stream": {"kind": "session", "id": "0d000000-0000-4000-8000-000000000001"}})
    .to_string()
}

#[tokio::test]
async fn fsa8_muse_session_without_a_turn_is_an_empty_session() {
    let mut log = FailureLog::new(SUITE, "fsa8_muse_session_without_a_turn");
    let temp = TempDir::new().expect("temp dir");
    let input = temp
        .path()
        .join("muse/sessions/2026/01/05/0d000000-0000-4000-8000-000000000001/session.jsonl");
    // A transaction frame of the two permission records, then the session's
    // metadata, lifecycle, naming and task records, and no `run` event.
    let child = |index: u64, payload_type: &str| json!({"child_index": index, "record_json": muse_record(index, payload_type, json!({}))});
    let frame = json!({"retained_frame": "session_permission_transaction",
                       "transaction_id": "t1", "frame_schema_version": 1,
                       "outer_log_ordinal": 0, "content_sha256": "0",
                       "children": [child(0, "runtime.session.permission_format_declared"),
                                    child(1, "runtime.session.permission_profile_committed")]})
    .to_string();
    let lines = vec![
        frame,
        muse_record(
            2,
            "runtime.session.metadata",
            json!({"kind": "metadata", "record": {"workspace_root": "/synthetic/muse-work"}}),
        ),
        muse_record(
            3,
            "session.opened.observed",
            json!({"kind": "session_opened"}),
        ),
        muse_record(
            4,
            "runtime.session",
            json!({"kind": "agent_tree_initialized"}),
        ),
        muse_record(5, "runtime.command_intake.session_name.received", json!({})),
        muse_record(6, "runtime.session.task", json!({"state": "proposed"})),
        muse_record(7, "session.name.changed", json!({"name": "synthetic-name"})),
        muse_record(8, "session.end", json!({"kind": "session_end"})),
    ];
    write_lines(&input, &lines);
    // The reader hands on one event, the header: the native records of a
    // reader conversion are the events it hands on.
    assert_empty_session(&mut log, &input, SessionFileAgent::Muse, 1).await;

    let mut foreign = lines;
    foreign.push(muse_record(9, "fsa8.future.record", json!({})));
    write_lines(&input, &foreign);
    let error = convert_native_session(&input, &options(SessionFileAgent::Muse))
        .await
        .expect_err("a record Muse does not write is carried raw, with no conversation");
    log.note(&format!("muse (refused): {error:#}"));
    assert!(error.downcast_ref::<EmptySession>().is_none(), "{error:#}");
}

#[tokio::test]
async fn fsa8_antigravity_trajectory_without_a_step_is_an_empty_session() {
    use ah_agents::agy_session::trajectory::fixture::write_database;
    let mut log = FailureLog::new(SUITE, "fsa8_antigravity_trajectory_without_a_step");
    let temp = TempDir::new().expect("temp dir");
    let id = "0c000000-0000-4000-8000-0000000000f8";
    let input = temp.path().join(format!(".gemini/antigravity-cli/conversations/{id}.db"));
    write_database(&input, id, &[]);
    assert_empty_session(&mut log, &input, SessionFileAgent::AntiGravity, 0).await;
}

// ---------------------------------------------------------------------------
// Prefix stability
// ---------------------------------------------------------------------------

/// Convert every line prefix of `lines` at `path` (and each prefix with half
/// of the next line, a record still being written), and require each to be
/// a prefix of the whole file's frames.
async fn assert_prefix_stable(
    log: &mut FailureLog,
    path: &Path,
    agent: SessionFileAgent,
    lines: &[String],
) {
    write_lines(path, lines);
    let full = convert_native_session(path, &options(agent))
        .await
        .expect("convert the whole file");
    assert!(full.prefix_stable);
    assert_eq!(full.frames.first().map(|frame| frame.seq), Some(1));
    for count in 1..lines.len() {
        for partial in [false, true] {
            let mut text = lines[..count].join("\n");
            text.push('\n');
            if partial {
                text.push_str(&lines[count][..lines[count].len() / 2]);
            }
            std::fs::write(path, &text).expect("write prefix");
            let prefix = match convert_native_session(path, &options(agent)).await {
                Ok(prefix) => prefix,
                // A prefix with no conversation event yet is refused (R2);
                // nothing is uploaded for it.
                Err(error) => {
                    log.note(&format!("{count} lines (partial {partial}): {error:#}"));
                    assert!(format!("{error:#}").contains("parsed no conversation events"));
                    continue;
                }
            };
            log.note(&format!(
                "{} {count} lines (partial {partial}): {} of {} frames",
                agent.as_str(),
                prefix.frames.len(),
                full.frames.len()
            ));
            assert!(
                prefix.frames.len() <= full.frames.len()
                    && prefix.frames[..] == full.frames[..prefix.frames.len()],
                "{} lines (partial {partial}) of {}: the frames are not a prefix of the whole \
                 file's",
                count,
                path.display()
            );
            assert_eq!(prefix.stats.uncovered_tail_bytes > 0, partial);
        }
    }
}

#[tokio::test]
async fn conversion_is_prefix_stable_for_every_jsonl_format() {
    let mut log = FailureLog::new(SUITE, "conversion_is_prefix_stable");
    let temp = TempDir::new().expect("temp dir");
    let (claude, sub_agent) = claude_fixture(temp.path());
    assert_prefix_stable(
        &mut log,
        &claude,
        SessionFileAgent::ClaudeCode,
        &claude_lines(),
    )
    .await;
    assert_prefix_stable(
        &mut log,
        &sub_agent,
        SessionFileAgent::ClaudeCode,
        &claude_sub_agent_lines(),
    )
    .await;
    let codex = codex_rollout(temp.path(), CODEX_SESSION);
    assert_prefix_stable(&mut log, &codex, SessionFileAgent::Codex, &codex_lines()).await;
    let (conversation, _) = agy_fixture(temp.path());
    assert_prefix_stable(
        &mut log,
        &conversation.transcript_full_path,
        SessionFileAgent::AntiGravity,
        &agy_lines(),
    )
    .await;
    assert_prefix_stable(
        &mut log,
        &gemini_path(temp.path()),
        SessionFileAgent::Gemini,
        &gemini_lines(),
    )
    .await;
    assert_prefix_stable(
        &mut log,
        &qwen_path(temp.path()),
        SessionFileAgent::Qwen,
        &qwen_lines(),
    )
    .await;
    let copilot = temp.path().join(format!(
        ".copilot/session-state/{COPILOT_SESSION}/events.jsonl"
    ));
    assert_prefix_stable(
        &mut log,
        &copilot,
        SessionFileAgent::Copilot,
        &copilot_lines(),
    )
    .await;
    let grok = temp.path().join(format!(
        ".grok/sessions/%2Fsynthetic/{GROK_SESSION}/chat_history.jsonl"
    ));
    assert_prefix_stable(&mut log, &grok, SessionFileAgent::Grok, &grok_lines()).await;
    let goose = temp.path().join(".local/share/goose/sessions/20260105_060000.jsonl");
    assert_prefix_stable(
        &mut log,
        &goose,
        SessionFileAgent::Goose,
        &goose_jsonl_lines(),
    )
    .await;
}

// ---------------------------------------------------------------------------
// The command
// ---------------------------------------------------------------------------

#[test]
fn cli_import_reports_provenance() {
    let mut log = FailureLog::new(SUITE, "cli_import_reports_provenance");
    let temp = TempDir::new().expect("temp dir");
    let (parent, _) = claude_fixture(temp.path());
    let output = temp.path().join("cli/claude.ahr");
    let run = Command::new(assert_cmd::cargo::cargo_bin!("ah"))
        .args(["--json", "session", "import", "--agent", "claude-code"])
        .arg(&parent)
        .arg("--output")
        .arg(&output)
        .reliable_output()
        .expect("run ah session import");
    log.output("ah --json session import", &run);
    assert!(run.status.success(), "ah session import failed");
    let result: Value = serde_json::from_slice(&run.stdout).expect("JSON result");
    let provenance = &result["provenance"];
    assert_eq!(provenance["native_session_id"], CLAUDE_SESSION);
    assert_eq!(provenance["converter_version"], json!(CONVERTER_VERSION));
    assert_eq!(provenance["git_branch"], "fsa-branch");
    assert_eq!(provenance["agent"], "claude-code");
    assert!(
        provenance["origin_host"].as_str().is_some_and(|host| !host.is_empty()),
        "the origin host defaults to this machine's name"
    );
    assert_eq!(
        result["sub_agents"][0]["provenance"]["parent_native_session_id"],
        CLAUDE_SESSION
    );
    assert!(output.exists());
}
