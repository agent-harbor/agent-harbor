// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FSA2m class M10: Codex `response_item` payload types that projected only
//! to `Unknown`, and the `event_msg` types no response item mirrors.
//!
//! The import audit of the macOS fleet found `custom_tool_call` and
//! `custom_tool_call_output` (the freeform tools, `apply_patch` among them;
//! about 82,000 records each in 1,200 sessions), multi-agent `agent_message`
//! items, `web_search_call`, `ghost_snapshot` and `tool_search_*` falling to
//! `Unknown` in `CodexSessionWatcher`, so tool calls and their outputs were
//! lost from every converted session. The fixtures are synthetic
//! reconstructions of the record shapes (field paths and value types, at
//! Codex 0.159–0.160) and hold no real transcript content. The decisions are
//! documented in `docs/research/Codex-Session-File-Format.md` § "Response
//! items" and § "Event messages".
//!
//! Each test writes its full output to its own log under
//! `target/test-logs/codex-response-items/` and names that log, with its
//! size, when it fails.

use std::io::Write as _;
use std::path::PathBuf;

use ah_agents::session_watchers::codex::CodexSessionEventParser;
use ah_agents::session_watchers::{CodexSessionWatcher, SessionEntryType, SessionFileEvent};
use anyhow::{Context, Result, ensure};

const TOOLS_FIXTURE: &str = include_str!("fixtures/codex/response-items-tools.jsonl");
const OTHER_FIXTURE: &str = include_str!("fixtures/codex/response-items-other.jsonl");

/// A per-test log file; see the module docs.
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Result<Self> {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/codex-response-items");
        std::fs::create_dir_all(&directory)
            .with_context(|| format!("create log directory {}", directory.display()))?;
        let path = directory.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, format!("{name}\n"))
            .with_context(|| format!("create test log {}", path.display()))?;
        Ok(Self { path })
    }

    fn note(&self, message: impl AsRef<str>) -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .with_context(|| format!("open test log {}", self.path.display()))?;
        writeln!(file, "{}", message.as_ref())?;
        Ok(())
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }
}

/// The events of each line of `fixture`, through the production parser;
/// any refused record fails the test.
fn project(log: &TestLog, fixture: &str) -> Result<Vec<Vec<SessionFileEvent>>> {
    let mut parser = CodexSessionEventParser::new(0);
    let mut projected = parser.parse_new_content(fixture.as_bytes());
    projected.extend(parser.finish());
    log.note(format!("{projected:#?}"))?;
    let lines = fixture.lines().filter(|line| !line.trim().is_empty()).count();
    ensure!(
        projected.len() == lines,
        "one result per record; {}",
        log.hint()
    );
    projected
        .into_iter()
        .enumerate()
        .map(|(index, result)| {
            result.map_err(|error| {
                anyhow::anyhow!("line {} was refused: {error}; {}", index + 1, log.hint())
            })
        })
        .collect()
}

/// The no-event reason name of fixture line `line` (1-based).
fn reason_of(fixture: &str, line: usize) -> Result<Option<&'static str>> {
    let text = fixture.lines().nth(line - 1).context("fixture line exists")?;
    let record: serde_json::Value = serde_json::from_str(text).context("fixture line is JSON")?;
    Ok(CodexSessionWatcher::no_event_reason(&record).map(|reason| reason.as_str()))
}

/// Every `ToolResult` in `events` completes a `ToolUse` that came before it
/// (by tool id), and every `ToolUse` is completed: the pairing an import
/// performs (`events_to_timeline_with_orphans`), with no orphan either way.
fn assert_paired(log: &TestLog, events: &[&SessionFileEvent]) -> Result<()> {
    let mut open = Vec::new();
    for event in events {
        match &event.entry_type {
            SessionEntryType::ToolUse { tool_id, .. } => {
                open.push(tool_id.clone().context("a tool call has an id")?)
            }
            SessionEntryType::ToolResult { tool_id, .. } => {
                let position = open.iter().position(|id| id == tool_id);
                ensure!(
                    position.is_some(),
                    "tool result {tool_id} completes no call; {}",
                    log.hint()
                );
                if let Some(position) = position {
                    open.remove(position);
                }
            }
            _ => {}
        }
    }
    ensure!(
        open.is_empty(),
        "calls without a result: {open:?}; {}",
        log.hint()
    );
    Ok(())
}

/// `custom_tool_call` becomes a `ToolUse` of the freeform tool whose
/// `args.input` is the whole freeform input (the patch), and its
/// `custom_tool_call_output` the `ToolResult` that completes it, whether the
/// output is a string (Codex up to 0.15x) or an array of content items
/// (0.160). A `function_call_output` of content items keeps its text too.
#[test]
fn m10_freeform_tool_calls_convert_and_pair_with_their_outputs() -> Result<()> {
    let log = TestLog::new("freeform-tool-calls")?;
    let per_line = project(&log, TOOLS_FIXTURE)?;

    let only = |line: usize| -> Result<&SessionEntryType> {
        match per_line[line - 1].as_slice() {
            [event] if event.raw_json.is_some() => Ok(&event.entry_type),
            other => anyhow::bail!(
                "line {line}: expected one event with its raw record, got {other:?}; {}",
                log.hint()
            ),
        }
    };
    ensure!(
        matches!(only(3)?, SessionEntryType::ToolUse { tool_name, tool_id: Some(id), args }
            if tool_name == "apply_patch" && id == "call_patch_0001"
                && args["input"].as_str().is_some_and(|input|
                    input.starts_with("*** Begin Patch") && input.contains("+howdy"))),
        "apply_patch is a tool use carrying its patch; {}",
        log.hint()
    );
    ensure!(
        matches!(only(4)?, SessionEntryType::ToolResult { tool_id, content, is_error: false }
            if tool_id == "call_patch_0001" && content.contains("M greet.txt")),
        "the patch output completes the patch call; {}",
        log.hint()
    );
    ensure!(
        matches!(only(5)?, SessionEntryType::ToolUse { tool_name, tool_id: Some(id), args }
            if tool_name == "exec" && id == "call_exec_0002" && args["input"] == "cat greet.txt"),
        "a 0.160 freeform exec call is a tool use; {}",
        log.hint()
    );
    ensure!(
        matches!(only(6)?, SessionEntryType::ToolResult { tool_id, content, .. }
            if tool_id == "call_exec_0002" && content == "Exit code: 0\nhowdy"),
        "a content-item output keeps its text items; {}",
        log.hint()
    );
    ensure!(
        matches!(only(8)?, SessionEntryType::ToolResult { tool_id, content, .. }
            if tool_id == "call_view_0003" && content == "chart.png attached"),
        "a function_call_output of content items keeps its text; {}",
        log.hint()
    );
    Ok(())
}

/// A hosted web search (`web_search_call`) is one completed record; it is a
/// `web_search` tool execution whose arguments are the action (queries,
/// URLs, pattern), completed by the same record. Tool search pairs by its
/// `call_id`. Image generation is a tool execution whose result is its
/// status, not the base64 image. Nothing in the file is left unpaired.
#[test]
fn m10_hosted_tool_items_are_paired_tool_executions() -> Result<()> {
    let log = TestLog::new("hosted-tool-items")?;
    let per_line = project(&log, TOOLS_FIXTURE)?;

    for (line, field, expected) in [
        (9, "/queries/1", "example tool changelog"),
        (10, "/url", "https://example.com/releases"),
        (11, "/pattern", "howdy"),
    ] {
        ensure!(
            matches!(per_line[line - 1].as_slice(),
                [use_event, result_event]
                    if matches!(&use_event.entry_type, SessionEntryType::ToolUse {
                        tool_name, tool_id: Some(call), args }
                        if tool_name == "web_search"
                            && args.pointer(field).and_then(serde_json::Value::as_str) == Some(expected)
                            && matches!(&result_event.entry_type, SessionEntryType::ToolResult {
                                tool_id, is_error: false, .. } if tool_id == call))),
            "line {line} is a completed web_search call; {}",
            log.hint()
        );
    }
    ensure!(
        matches!(per_line[11].as_slice(), [_, result]
            if matches!(&result.entry_type, SessionEntryType::ToolResult { is_error: true, .. })),
        "a failed web search is an error result; {}",
        log.hint()
    );
    ensure!(
        matches!(per_line[12].as_slice(), [event]
            if matches!(&event.entry_type, SessionEntryType::ToolUse { tool_name, tool_id: Some(id), args }
                if tool_name == "tool_search" && id == "call_search_0004" && args["query"] == "calendar")),
        "tool_search_call is a tool use; {}",
        log.hint()
    );
    ensure!(
        matches!(per_line[13].as_slice(), [event]
            if matches!(&event.entry_type, SessionEntryType::ToolResult { tool_id, content, .. }
                if tool_id == "call_search_0004" && content.contains("list_events"))),
        "tool_search_output completes it with the tools found; {}",
        log.hint()
    );
    ensure!(
        matches!(per_line[14].as_slice(), [use_event, result_event]
            if matches!(&use_event.entry_type, SessionEntryType::ToolUse { tool_name, tool_id: Some(id), args }
                if tool_name == "image_generation" && id == "ig_0005"
                    && args["revised_prompt"] == "A small greeting card")
                && matches!(&result_event.entry_type, SessionEntryType::ToolResult { tool_id, content, .. }
                    if tool_id == "ig_0005" && content == "completed")),
        "image generation is a tool execution without the image as its text; {}",
        log.hint()
    );

    let all: Vec<&SessionFileEvent> = per_line.iter().flatten().collect();
    assert_paired(&log, &all)?;
    ensure!(
        !all.iter()
            .any(|event| matches!(event.entry_type, SessionEntryType::Unknown { .. })),
        "no record of the tools fixture is Unknown; {}",
        log.hint()
    );
    Ok(())
}

/// Multi-agent `agent_message` items become assistant messages that name
/// their sender and recipient; an encrypted (multi-agent v2) body is marked,
/// and an item with no content has the `empty-content` reason. Response
/// items that hold no conversation have a documented no-event reason; a tool
/// search without a `call_id` and the `event_msg` types no response item
/// mirrors are carried as `Unknown` with their raw record; a payload type
/// this reader does not know is still handed on.
#[test]
fn m10_agent_messages_and_non_conversational_items_are_decided() -> Result<()> {
    let log = TestLog::new("agent-messages-and-other-items")?;
    let per_line = project(&log, OTHER_FIXTURE)?;

    let agent_message = |line: usize| -> Option<&str> {
        match per_line[line - 1].as_slice() {
            [
                SessionFileEvent {
                    entry_type:
                        SessionEntryType::AgentMessage {
                            content,
                            is_thinking: false,
                        },
                    raw_json: Some(_),
                    ..
                },
            ] => Some(content.as_str()),
            _ => None,
        }
    };
    ensure!(
        agent_message(2) == Some("Message from /root to /root/reviewer:\nReview greet.txt."),
        "a plaintext inter-agent message converts; {}",
        log.hint()
    );
    ensure!(
        agent_message(3).is_some_and(|content| content
            .starts_with("Message from /root to /root/tester:\nMessage Type: NEW_TASK")
            && content.ends_with("[encrypted message body]")
            && !content.contains("ZW5jcnlwdGVk")),
        "an encrypted message keeps its readable header and marks its body; {}",
        log.hint()
    );

    for (line, reason) in [
        (4, "empty-content"),
        (5, "ghost-snapshot"),
        (6, "instructions"),
        (7, "runtime-state"),
        (8, "runtime-state"),
        (9, "runtime-state"),
        (10, "runtime-state"),
        (15, "ui-event"),
    ] {
        ensure!(
            per_line[line - 1].is_empty(),
            "line {line} projects to no event; {}",
            log.hint()
        );
        let actual = reason_of(OTHER_FIXTURE, line)?;
        ensure!(
            actual == Some(reason),
            "line {line}: reason {actual:?}, expected {reason}; {}",
            log.hint()
        );
    }

    for (line, description) in [
        (11, "tool_search_call without a call_id"),
        (12, "tool_search_output without a call_id"),
        (13, "thread_rolled_back"),
        (14, "error"),
        (16, "a_payload_type_from_a_future_codex"),
    ] {
        ensure!(
            matches!(per_line[line - 1].as_slice(), [SessionFileEvent {
                entry_type: SessionEntryType::Unknown { description: actual },
                raw_json: Some(raw),
                ..
            }] if actual.contains(description) && Some(raw.as_str()) == OTHER_FIXTURE.lines().nth(line - 1)),
            "line {line} is carried as Unknown with its raw record; {}",
            log.hint()
        );
    }
    let all: Vec<&SessionFileEvent> = per_line.iter().flatten().collect();
    assert_paired(&log, &all)?;
    Ok(())
}
