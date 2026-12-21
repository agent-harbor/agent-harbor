// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the read injection
//! (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § "The read
//! injection"; SAC-M16 phase 2c): the decision, the response writers, the
//! latch, the ledger and the session events.
//!
//! No mocks. The decision is a pure function of a request body; the writers
//! are pure state machines over provider bytes, whose ledger step is a plain
//! closure the test inspects (the real ledger is exercised by the stage
//! tests); the stage tests use a real ledger file (and `/dev/full` for a
//! ledger that cannot be written) and read the session events back from a
//! real Unix socket in the task manager's wire format. The tests through the
//! MITM (the request forwarded byte for byte, HTTP/1.1 and HTTP/2) are in
//! `crate::mitm`'s tests.
//!
//! Each test names its falsifying mutation (the change to the code under test
//! that must make it fail) and its negative control (the case that shows the
//! assertion is not vacuous).

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::agent_config_delivery::{
    ConversationRule, ProxyDeliverySpec, ReadInjection, ReadToolForm, ReadTrigger, ReadValue,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::*;
use crate::agent_config_delivery::AgentConfigDelivery;

const AGENTS_MD_KEY: &str = "agent-config.instructions.agents-md";
const ROOT: &str = "/ws/AGENTS.md";
const CONVERSATION_HEADER: &str = "x-claude-code-session-id";
const SUBAGENT_HEADER: &str = "x-claude-code-agent-id";

/// A per-test log under the system temporary directory, named on failure.
struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("llm_api_proxy_read_injection_logs");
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
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "read-injection test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn claude_read_tool() -> ReadToolForm {
    ReadToolForm {
        name: "Read".to_string(),
        path_argument: "file_path".to_string(),
        path_template: None,
        other_arguments: BTreeMap::new(),
        load_marker: Some("Contents of {path}".to_string()),
        touch_tools: Vec::new(),
    }
}

fn claude_injection() -> ReadInjection {
    ReadInjection {
        tool: claude_read_tool(),
        conversation: ConversationRule::Headers {
            conversation: CONVERSATION_HEADER.to_string(),
            subagent: Some(SUBAGENT_HEADER.to_string()),
        },
        values: vec![ReadValue {
            key: AGENTS_MD_KEY.to_string(),
            path: PathBuf::from(ROOT),
            trigger: ReadTrigger::SessionStart,
        }],
    }
}

/// Claude Code's `Read` declaration (its schema's shape: one required path,
/// optional range arguments).
fn read_declaration() -> Value {
    json!({
        "name": "Read",
        "description": "Reads a file from the local filesystem.",
        "input_schema": {
            "type": "object",
            "properties": {
                "file_path": {"type": "string"},
                "offset": {"type": "number"},
                "limit": {"type": "number"}
            },
            "required": ["file_path"]
        }
    })
}

fn bash_declaration() -> Value {
    json!({
        "name": "Bash",
        "description": "Runs a command.",
        "input_schema": {
            "type": "object",
            "properties": {"command": {"type": "string"}},
            "required": ["command"]
        }
    })
}

fn user(text: &str) -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": text}]})
}

/// An Anthropic Messages request with `tools` and `messages`.
fn anthropic_request(tools: Vec<Value>, messages: Vec<Value>) -> Value {
    json!({
        "model": "claude-test",
        "max_tokens": 1024,
        "stream": true,
        "tools": tools,
        "messages": messages,
    })
}

/// The conversation's first main-loop request: the tools, one user turn.
fn first_request() -> Value {
    anthropic_request(
        vec![read_declaration(), bash_declaration()],
        vec![user("summarise the repository")],
    )
}

/// The request after the injection: the injected call and its result.
fn second_request(call_id: &str, result: Value) -> Value {
    anthropic_request(
        vec![read_declaration(), bash_declaration()],
        vec![
            user("summarise the repository"),
            json!({"role": "assistant", "content": [
                {"type": "thinking", "thinking": "…", "signature": "c2ln"},
                {"type": "tool_use", "id": call_id, "name": "Read", "input": {"file_path": ROOT}},
            ]}),
            json!({"role": "user", "content": [result]}),
        ],
    )
}

fn decide_anthropic(payload: &Value) -> ReadDecision {
    decide(&claude_injection(), NoteWire::AnthropicMessages, payload)
}

/// The injected call the writer tests hand the writer (a fixed id, so two
/// runs over the same bytes deliver the same bytes).
fn test_call(wire: ReadWire) -> InjectedCall {
    let mut arguments = serde_json::Map::new();
    arguments.insert("file_path".to_string(), json!(ROOT));
    InjectedCall {
        id: format!("{}test1", wire.id_prefix()),
        tool: "Read".to_string(),
        path: ROOT.to_string(),
        key: AGENTS_MD_KEY.to_string(),
        trigger: "session start",
        arguments,
    }
}

/// A provider's Anthropic stream: a signed thinking block, the model's text,
/// the model's own tool call, the tool-use stop.
const ANTHROPIC_REASONING: &str = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_provider_1","type":"message","role":"assistant","model":"claude-test","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":12,"output_tokens":1}}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}

event: ping
data: {"type": "ping"}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"The user wants a summary."}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"c2lnbmF0dXJl"}}

event: content_block_stop
data: {"type":"content_block_stop","index":0}

"#;

const ANTHROPIC_TURN: &str = r#"event: content_block_start
data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"MODELTEXT I will list the files."}}

event: content_block_stop
data: {"type":"content_block_stop","index":1}

event: content_block_start
data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_model_1","name":"Bash","input":{}}}

event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"command\":"}}

event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\"ls\"}"}}

event: content_block_stop
data: {"type":"content_block_stop","index":2}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":57}}

"#;

const ANTHROPIC_STOP: &str = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

fn anthropic_stream() -> String {
    format!("{ANTHROPIC_REASONING}{ANTHROPIC_TURN}{ANTHROPIC_STOP}")
}

/// A provider's Chat Completions stream: the role, reasoning, the model's
/// text and tool call, the finish, the usage, `[DONE]`.
const CHAT_HEAD: &str = concat!(
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"thinking about it\"},\"finish_reason\":null}]}\n\n",
);

const CHAT_TURN: &str = concat!(
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"MODELTEXT hello\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_model_1\",\"type\":\"function\",\"function\":{\"name\":\"bash\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"command\\\":\\\"ls\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
);

const CHAT_USAGE: &str = "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n";

const CHAT_DONE: &str = "data: [DONE]\n\n";

fn chat_stream() -> String {
    format!("{CHAT_HEAD}{CHAT_TURN}{CHAT_USAGE}{CHAT_DONE}")
}

/// What the ledger step was handed, owned.
#[derive(Debug, Clone)]
struct Recorded {
    original: Vec<u8>,
    delivered: Vec<u8>,
    withheld_text: String,
    withheld_calls: Vec<Value>,
}

/// Run the writer over `chunks` with a ledger step that accepts (or refuses,
/// with `accept: false`) the edit: what the agent got, the outcome, and what
/// the ledger step was handed.
fn run(
    wire: ReadWire,
    streaming: bool,
    chunks: &[&[u8]],
    accept: bool,
) -> (Vec<u8>, EditOutcome, Vec<Recorded>) {
    let mut editor = ResponseEditor::new(wire, streaming, vec![test_call(wire)]);
    let mut recorded = Vec::new();
    let mut out = Vec::new();
    {
        let mut commit = |record: &EditRecord<'_>| {
            recorded.push(Recorded {
                original: record.provider_original.to_vec(),
                delivered: record.delivered.to_vec(),
                withheld_text: record.withheld_text.to_string(),
                withheld_calls: record.withheld_calls.to_vec(),
            });
            if accept {
                Ok(())
            } else {
                Err("the ledger is full".to_string())
            }
        };
        for chunk in chunks {
            out.extend(editor.push(chunk, &mut commit));
        }
        out.extend(editor.finish(&mut commit));
    }
    (out, editor.outcome().clone(), recorded)
}

/// The events of an SSE body, parsed.
fn events(body: &[u8]) -> Vec<crate::question_rewrite::stream::Event> {
    let mut rest = body.to_vec();
    let mut parsed = Vec::new();
    while let Some(end) = crate::question_rewrite::stream::event_end(&rest) {
        let raw: Vec<u8> = rest.drain(..end).collect();
        parsed.push(crate::question_rewrite::stream::Event::parse(raw));
    }
    assert!(
        rest.iter().all(u8::is_ascii_whitespace),
        "a partial event at the end: {}",
        String::from_utf8_lossy(&rest)
    );
    parsed
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

// ---------------------------------------------------------------------------
// The decision
// ---------------------------------------------------------------------------

/// The conversation's first tool-declaring request is due; once the file is
/// present it is not. Falsifying mutation: `decide` ignoring presence (the
/// second request is then due again). Negative control: the first request,
/// which has no read of the file, is due.
#[test]
fn the_first_tool_declaring_request_is_due_and_a_present_file_is_not() {
    assert_eq!(
        decide_anthropic(&first_request()),
        ReadDecision::Due(vec![0])
    );
    let present = second_request(
        "toolu_agentharbor_read_1",
        json!({"type": "tool_result", "tool_use_id": "toolu_agentharbor_read_1", "content": "SACM16ROOT"}),
    );
    assert_eq!(decide_anthropic(&present), ReadDecision::NothingDue);
}

/// Presence counts an injected call (by its reserved id, even under another
/// name), the model's own read of the path (lexically the same path
/// counts), and the agent's own load marker in the history; a read of
/// another path, and the marker in a tool's description only, do not.
/// Falsifying mutation: `is_present` reading only the reserved id prefix
/// (the model's own read is then not present), or walking `tools` for the
/// marker. Negative control: the read of another path is due.
#[test]
fn presence_counts_injected_and_own_reads_and_the_load_marker() {
    let mut log = TestLog::new("presence_counts_injected_and_own_reads_and_the_load_marker");
    let with_assistant = |block: Value| {
        anthropic_request(
            vec![read_declaration()],
            vec![
                user("go"),
                json!({"role": "assistant", "content": [block]}),
                user("again"),
            ],
        )
    };
    let cases = [
        (
            "injected under another name",
            with_assistant(
                json!({"type": "tool_use", "id": "toolu_agentharbor_read_9", "name": "View", "input": {"file_path": ROOT}}),
            ),
            ReadDecision::NothingDue,
        ),
        (
            "the model's own read",
            with_assistant(
                json!({"type": "tool_use", "id": "toolu_01", "name": "Read", "input": {"file_path": "/ws/./pkg/../AGENTS.md"}}),
            ),
            ReadDecision::NothingDue,
        ),
        (
            "a read of another path",
            with_assistant(
                json!({"type": "tool_use", "id": "toolu_02", "name": "Read", "input": {"file_path": "/ws/pkg/AGENTS.md"}}),
            ),
            ReadDecision::Due(vec![0]),
        ),
        (
            "the agent's own load",
            anthropic_request(
                vec![read_declaration()],
                vec![user(&format!(
                    "<system-reminder>Contents of {ROOT} (project instructions):\nSACM16</system-reminder>"
                ))],
            ),
            ReadDecision::NothingDue,
        ),
    ];
    for (name, request, expected) in cases {
        let decision = decide_anthropic(&request);
        log.record(name, &decision);
        assert_eq!(decision, expected, "{name}");
    }
    let mut described = read_declaration();
    described["description"] = json!(format!("Contents of {ROOT}"));
    let tools_only = anthropic_request(vec![described], vec![user("go")]);
    assert_eq!(
        decide_anthropic(&tools_only),
        ReadDecision::Due(vec![0]),
        "a tool description is not history"
    );
}

/// A side request that declares no tools (a title, a quota probe) is never
/// edited. Falsifying mutation: drop the `NoTools` check (the request is
/// then `ToolNotDeclared`). Negative control: the same messages with the
/// tools are due.
#[test]
fn a_side_request_without_tools_is_never_edited() {
    let side = json!({"model": "claude-haiku", "max_tokens": 32, "messages": [user("title?")]});
    assert_eq!(decide_anthropic(&side), ReadDecision::NoTools);
    let empty = anthropic_request(Vec::new(), vec![user("title?")]);
    assert_eq!(decide_anthropic(&empty), ReadDecision::NoTools);
    assert_eq!(
        decide_anthropic(&first_request()),
        ReadDecision::Due(vec![0])
    );
}

/// Only a request that declares the mapped read tool with a schema the
/// record fills is eligible. Falsifying mutation: `schema_takes_the_call`
/// answering `Ok` without reading `required` (the schema requiring `limit`
/// is then due). Negative control: Claude Code's schema, with optional range
/// arguments, is due.
#[test]
fn only_a_request_declaring_the_mapped_read_tool_is_eligible() {
    let mut log = TestLog::new("only_a_request_declaring_the_mapped_read_tool_is_eligible");
    let mut no_path = read_declaration();
    no_path["input_schema"]["properties"] = json!({"path": {"type": "string"}});
    no_path["input_schema"]["required"] = json!(["path"]);
    let mut requires_more = read_declaration();
    requires_more["input_schema"]["required"] = json!(["file_path", "limit"]);
    let mut no_schema = read_declaration();
    no_schema.as_object_mut().unwrap().remove("input_schema");
    for (name, tools) in [
        ("only Bash", vec![bash_declaration()]),
        ("no file_path", vec![no_path]),
        ("requires limit", vec![requires_more]),
        ("no schema", vec![no_schema]),
    ] {
        let decision = decide_anthropic(&anthropic_request(tools, vec![user("go")]));
        log.record(name, &decision);
        assert!(
            matches!(decision, ReadDecision::ToolNotDeclared(_)),
            "{name}: {decision:?}"
        );
    }
    assert_eq!(
        decide_anthropic(&first_request()),
        ReadDecision::Due(vec![0])
    );
}

/// A response that may not be replaced by tool calls is not edited.
/// Falsifying mutation: drop the `suppression` check. Negative control: the
/// same request with `tool_choice: auto` is due.
#[test]
fn a_constrained_response_is_not_replaced() {
    let mut forced = first_request();
    forced["tool_choice"] = json!({"type": "tool", "name": "Bash"});
    let mut none = first_request();
    none["tool_choice"] = json!({"type": "none"});
    let mut prefill = first_request();
    prefill["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role": "assistant", "content": "Sure, "}));
    for request in [forced, none, prefill] {
        assert!(
            matches!(decide_anthropic(&request), ReadDecision::Suppressed(_)),
            "{request}"
        );
    }
    let mut auto = first_request();
    auto["tool_choice"] = json!({"type": "auto"});
    assert_eq!(decide_anthropic(&auto), ReadDecision::Due(vec![0]));
}

/// OpenAI Responses and Gemini have no writer yet (part 2): nothing is
/// injected there. Falsifying mutation: `ReadWire::of` mapping Responses to
/// a written wire. Negative control: Chat Completions is written.
#[test]
fn responses_and_gemini_wait_for_part_two() {
    let request = json!({"tools": [{"type": "function", "name": "Read"}], "input": []});
    for wire in [NoteWire::OpenAiResponses, NoteWire::GeminiGenerateContent] {
        assert_eq!(
            decide(&claude_injection(), wire, &request),
            ReadDecision::WireNotImplemented(wire)
        );
    }
    assert_eq!(
        ReadWire::of(NoteWire::OpenAiChatCompletions),
        Some(ReadWire::ChatCompletions)
    );
    assert_eq!(
        inference_wire("POST", "/v1/messages?beta=true"),
        Some(NoteWire::AnthropicMessages)
    );
    assert_eq!(
        inference_wire("POST", "https://api.example.com/api/v1/chat/completions"),
        Some(NoteWire::OpenAiChatCompletions)
    );
    assert_eq!(inference_wire("POST", "/v1/messages/count_tokens"), None);
    assert_eq!(inference_wire("GET", "/v1/messages"), None);
}

/// Chat Completions history: an assistant `tool_calls` entry whose
/// arguments (a JSON string) name the path makes the file present.
/// Falsifying mutation: `history_calls` not parsing the argument string.
/// Negative control: without that call the request is due.
#[test]
fn chat_completions_presence_reads_tool_call_arguments() {
    let tools = json!([{
        "type": "function",
        "function": {
            "name": "Read",
            "parameters": {"type": "object", "properties": {"file_path": {"type": "string"}}, "required": ["file_path"]}
        }
    }]);
    let first =
        json!({"model": "m", "tools": tools, "messages": [{"role": "user", "content": "go"}]});
    assert_eq!(
        decide(&claude_injection(), NoteWire::OpenAiChatCompletions, &first),
        ReadDecision::Due(vec![0])
    );
    let second = json!({"model": "m", "tools": tools, "messages": [
        {"role": "user", "content": "go"},
        {"role": "assistant", "content": null, "tool_calls": [{"id": "agentharbor_read_1", "type": "function", "function": {"name": "Read", "arguments": format!("{{\"file_path\":\"{ROOT}\"}}")}}]},
        {"role": "tool", "tool_call_id": "agentharbor_read_1", "content": "SACM16"},
    ]});
    assert_eq!(
        decide(
            &claude_injection(),
            NoteWire::OpenAiChatCompletions,
            &second
        ),
        ReadDecision::NothingDue
    );
}

/// A value whose trigger this proxy does not know is never due. Falsifying
/// mutation: treat `Unknown` as the session start. Negative control: the
/// root value beside it is due.
#[test]
fn a_value_with_an_unknown_trigger_is_never_due() {
    let mut injection = claude_injection();
    injection.values.insert(
        0,
        ReadValue {
            key: "agent-config.rules.pkg".to_string(),
            path: PathBuf::from("/ws/pkg/AGENTS.md"),
            trigger: ReadTrigger::Unknown,
        },
    );
    assert_eq!(
        decide(&injection, NoteWire::AnthropicMessages, &first_request()),
        ReadDecision::Due(vec![1])
    );
}

/// The conversation key: the conversation header, and the sub-agent header
/// when there is one; a body field; or the unnamed conversation.
/// Falsifying mutation: ignore the sub-agent header (a sub-agent then shares
/// its parent's latch).
#[test]
fn the_conversation_key_names_the_conversation_and_its_subagent() {
    let rule = claude_injection().conversation;
    let main = [(CONVERSATION_HEADER.to_string(), "conv-1".to_string())];
    let sub = [
        ("X-Claude-Code-Session-Id".to_string(), "conv-1".to_string()),
        (SUBAGENT_HEADER.to_string(), "agent-7".to_string()),
    ];
    let payload = json!({});
    assert_eq!(conversation_key(&rule, &main[..], &payload), "conv-1");
    assert_eq!(
        conversation_key(&rule, &sub[..], &payload),
        "conv-1/agent-7"
    );
    let none: [(String, String); 0] = [];
    assert_eq!(conversation_key(&rule, &none[..], &payload), "");
    let field = ConversationRule::BodyField {
        pointer: "/metadata/session".to_string(),
    };
    assert_eq!(
        conversation_key(&field, &none[..], &json!({"metadata": {"session": "s-9"}})),
        "s-9"
    );
    assert_eq!(
        conversation_key(&ConversationRule::Unnamed, &main[..], &payload),
        ""
    );
}

// ---------------------------------------------------------------------------
// The writers
// ---------------------------------------------------------------------------

/// Anthropic SSE: the reasoning reaches the agent as it arrives, byte for
/// byte; the model's text and its own call are withheld; the injected call
/// follows the kept reasoning at the next index, then the tool-use stop with
/// the provider's usage, then `message_stop`. The ledger step sees the
/// provider's bytes, the withheld text and call, and exactly the bytes the
/// agent gets. Falsifying mutations: pass a `text` block through (the
/// model's text reaches the agent); emit the injected block at index 0 (it
/// collides with the kept thinking block); call the ledger step after
/// returning the bytes (its `delivered` then lacks the tail). Negative
/// control: the reasoning prefix alone is relayed byte for byte.
#[test]
fn anthropic_sse_keeps_reasoning_withholds_the_turn_and_injects_the_read() {
    let mut log =
        TestLog::new("anthropic_sse_keeps_reasoning_withholds_the_turn_and_injects_the_read");
    let wire = ReadWire::AnthropicMessages;
    let stream = anthropic_stream();

    // The reasoning, on its own, passes as it arrives.
    let mut editor = ResponseEditor::new(wire, true, vec![test_call(wire)]);
    let mut never = |_: &EditRecord<'_>| -> Result<(), String> {
        panic!("no terminal step before message_stop")
    };
    let early = editor.push(ANTHROPIC_REASONING.as_bytes(), &mut never);
    assert_eq!(text(&early), ANTHROPIC_REASONING);
    let held = editor.push(ANTHROPIC_TURN.as_bytes(), &mut never);
    assert!(held.is_empty(), "the model's turn is held: {}", text(&held));
    assert_eq!(*editor.outcome(), EditOutcome::Pending);

    let (out, outcome, recorded) = run(wire, true, &[stream.as_bytes()], true);
    log.record("delivered", text(&out));
    log.record("recorded", &recorded);
    assert_eq!(outcome, EditOutcome::Injected);
    let delivered = text(&out);
    assert!(delivered.starts_with(ANTHROPIC_REASONING), "{delivered}");
    assert!(!delivered.contains("MODELTEXT"), "{delivered}");
    assert!(!delivered.contains("toolu_model_1"), "{delivered}");
    let parsed = events(&out);
    let tail: Vec<Value> = parsed
        .iter()
        .skip(events(ANTHROPIC_REASONING.as_bytes()).len())
        .map(|event| event.json.clone().expect("JSON"))
        .collect();
    assert_eq!(tail.len(), 5, "{tail:#?}");
    assert_eq!(tail[0]["type"], "content_block_start");
    assert_eq!(tail[0]["index"], 1);
    assert_eq!(tail[0]["content_block"]["type"], "tool_use");
    assert_eq!(
        tail[0]["content_block"]["id"],
        "toolu_agentharbor_read_test1"
    );
    assert_eq!(tail[0]["content_block"]["name"], "Read");
    assert_eq!(tail[0]["content_block"]["input"], json!({}));
    assert_eq!(tail[1]["delta"]["type"], "input_json_delta");
    assert_eq!(
        serde_json::from_str::<Value>(tail[1]["delta"]["partial_json"].as_str().unwrap()).unwrap(),
        json!({"file_path": ROOT})
    );
    assert_eq!(tail[2], json!({"type": "content_block_stop", "index": 1}));
    assert_eq!(tail[3]["type"], "message_delta");
    assert_eq!(tail[3]["delta"]["stop_reason"], "tool_use");
    assert_eq!(tail[3]["usage"], json!({"output_tokens": 57}), "usage kept");
    assert_eq!(tail[4]["type"], "message_stop");
    assert_eq!(
        parsed[0].json.as_ref().unwrap()["message"]["id"],
        "msg_provider_1",
        "the message id is kept"
    );
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].original, stream.as_bytes());
    assert_eq!(
        recorded[0].delivered, out,
        "the ledger sees exactly what is delivered"
    );
    assert_eq!(
        recorded[0].withheld_text,
        "MODELTEXT I will list the files."
    );
    assert_eq!(
        recorded[0].withheld_calls,
        vec![json!({"id": "toolu_model_1", "name": "Bash", "input": {"command": "ls"}})]
    );
}

/// The edit does not depend on where the provider's chunks split the
/// stream: every two-way split, and one byte at a time, deliver the same
/// bytes and the same ledger record. Falsifying mutation: parse each chunk
/// on its own (drop `pending`). Negative control: the one-chunk run, which
/// the others are compared with, injects.
#[test]
fn the_edit_holds_at_every_chunk_boundary() {
    for (wire, stream) in [
        (ReadWire::AnthropicMessages, anthropic_stream()),
        (ReadWire::ChatCompletions, chat_stream()),
    ] {
        let bytes = stream.as_bytes();
        let (whole, outcome, recorded) = run(wire, true, &[bytes], true);
        assert_eq!(outcome, EditOutcome::Injected, "{wire:?}");
        for split in 1..bytes.len() {
            let (out, outcome, again) = run(wire, true, &[&bytes[..split], &bytes[split..]], true);
            assert_eq!(outcome, EditOutcome::Injected, "{wire:?} split at {split}");
            assert_eq!(out, whole, "{wire:?} split at {split}");
            assert_eq!(
                again[0].delivered, recorded[0].delivered,
                "{wire:?} split at {split}"
            );
        }
        let singles: Vec<&[u8]> = bytes.chunks(1).collect();
        let (out, outcome, _) = run(wire, true, &singles, true);
        assert_eq!(
            (out, outcome),
            (whole, EditOutcome::Injected),
            "{wire:?} byte by byte"
        );
    }
}

/// A kept reasoning block after a withheld one is renumbered, since block
/// indices are contiguous on the wire; its content and signature are
/// unchanged. Falsifying mutation: leave the renumbered index as it was
/// (index 1 then follows nothing at index 0). Negative control: the
/// injected call takes the index after it.
#[test]
fn a_reasoning_block_after_withheld_text_is_renumbered_unchanged() {
    let stream = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_2\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"MODELTEXT\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"ENCRYPTED\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":9}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let (out, outcome, _) = run(
        ReadWire::AnthropicMessages,
        true,
        &[stream.as_bytes()],
        true,
    );
    assert_eq!(outcome, EditOutcome::Injected);
    let parsed: Vec<Value> = events(&out).into_iter().filter_map(|event| event.json).collect();
    let starts: Vec<&Value> =
        parsed.iter().filter(|event| event["type"] == "content_block_start").collect();
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[0]["index"], 0);
    assert_eq!(
        starts[0]["content_block"],
        json!({"type": "redacted_thinking", "data": "ENCRYPTED"})
    );
    assert_eq!(starts[1]["index"], 1);
    assert_eq!(starts[1]["content_block"]["type"], "tool_use");
    assert!(!text(&out).contains("MODELTEXT"));
}

/// Anthropic JSON: the reasoning blocks are kept in place, the text and
/// call replaced by the injected `tool_use`, `stop_reason: tool_use`, the
/// ids and usage kept. Falsifying mutation: keep the `text` block.
/// Negative control: a body with only the model's text still gets the call.
#[test]
fn anthropic_json_replaces_the_turn_and_keeps_reasoning_ids_and_usage() {
    let body = json!({
        "id": "msg_json_1", "type": "message", "role": "assistant", "model": "claude-test",
        "content": [
            {"type": "thinking", "thinking": "hmm", "signature": "c2ln"},
            {"type": "text", "text": "MODELTEXT"},
            {"type": "tool_use", "id": "toolu_model_2", "name": "Bash", "input": {"command": "ls"}},
        ],
        "stop_reason": "tool_use", "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 4},
    })
    .to_string();
    let (out, outcome, recorded) =
        run(ReadWire::AnthropicMessages, false, &[body.as_bytes()], true);
    assert_eq!(outcome, EditOutcome::Injected);
    let message: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(message["id"], "msg_json_1");
    assert_eq!(
        message["usage"],
        json!({"input_tokens": 3, "output_tokens": 4})
    );
    assert_eq!(message["stop_reason"], "tool_use");
    assert_eq!(
        message["content"],
        json!([
            {"type": "thinking", "thinking": "hmm", "signature": "c2ln"},
            {"type": "tool_use", "id": "toolu_agentharbor_read_test1", "name": "Read", "input": {"file_path": ROOT}},
        ])
    );
    assert_eq!(recorded[0].withheld_text, "MODELTEXT");
    assert_eq!(recorded[0].delivered, out);
    let text_only = json!({
        "id": "msg_json_2", "type": "message", "role": "assistant",
        "content": [{"type": "text", "text": "Done."}],
        "stop_reason": "end_turn", "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1},
    })
    .to_string();
    let (out, outcome, _) = run(
        ReadWire::AnthropicMessages,
        false,
        &[text_only.as_bytes()],
        true,
    );
    assert_eq!(outcome, EditOutcome::Injected);
    let message: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(message["content"][0]["type"], "tool_use");
}

/// Chat Completions SSE: the role and reasoning chunks pass as they arrive;
/// the text and tool-call chunks are left out; the injected calls come in
/// one chunk before the finish chunk, whose `finish_reason` becomes
/// `tool_calls`; the usage chunk and `[DONE]` follow. Falsifying mutation:
/// emit the provider's `tool_calls` chunks (the model's call reaches the
/// agent). Negative control: the head is relayed byte for byte.
#[test]
fn chat_sse_keeps_reasoning_withholds_the_turn_and_injects_the_read() {
    let mut log = TestLog::new("chat_sse_keeps_reasoning_withholds_the_turn_and_injects_the_read");
    let (out, outcome, recorded) = run(
        ReadWire::ChatCompletions,
        true,
        &[chat_stream().as_bytes()],
        true,
    );
    log.record("delivered", text(&out));
    assert_eq!(outcome, EditOutcome::Injected);
    let delivered = text(&out);
    assert!(delivered.starts_with(CHAT_HEAD), "{delivered}");
    assert!(!delivered.contains("MODELTEXT"), "{delivered}");
    assert!(!delivered.contains("call_model_1"), "{delivered}");
    assert!(
        delivered.ends_with(&format!("{CHAT_USAGE}{CHAT_DONE}")),
        "{delivered}"
    );
    let parsed: Vec<Value> = events(&out).into_iter().filter_map(|event| event.json).collect();
    let injected = &parsed[2];
    assert_eq!(injected["id"], "chatcmpl-1");
    assert_eq!(injected["model"], "m");
    let call = &injected["choices"][0]["delta"]["tool_calls"][0];
    assert_eq!(call["id"], "agentharbor_read_test1");
    assert_eq!(call["type"], "function");
    assert_eq!(call["function"]["name"], "Read");
    assert_eq!(
        serde_json::from_str::<Value>(call["function"]["arguments"].as_str().unwrap()).unwrap(),
        json!({"file_path": ROOT})
    );
    assert_eq!(parsed[3]["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(recorded[0].withheld_text, "MODELTEXT hello");
    assert_eq!(
        recorded[0].withheld_calls,
        vec![json!({"id": "call_model_1", "name": "bash", "input": {"command": "ls"}})]
    );
    assert_eq!(recorded[0].delivered, out);
}

/// A Chat Completions role sent in the same delta as the model's text keeps
/// its place: only the text is left out of that chunk, so the agent still
/// gets the message's role before the injected calls. Falsifying mutation:
/// count a delta with only its `role` as empty (the chunk is then dropped
/// and the role never reaches the agent). Negative control: the text is
/// withheld.
#[test]
fn a_role_sent_with_the_models_text_is_kept() {
    let head = "data: {\"id\":\"chatcmpl-2\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"MODELTEXT hi\"},\"finish_reason\":null}]}\n\n";
    let finish = "data: {\"id\":\"chatcmpl-2\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    let stream = format!("{head}{finish}{CHAT_DONE}");
    let (out, outcome, recorded) = run(ReadWire::ChatCompletions, true, &[stream.as_bytes()], true);
    assert_eq!(outcome, EditOutcome::Injected);
    assert!(!text(&out).contains("MODELTEXT"), "{}", text(&out));
    assert_eq!(recorded[0].withheld_text, "MODELTEXT hi");
    let parsed: Vec<Value> = events(&out).into_iter().filter_map(|event| event.json).collect();
    assert_eq!(parsed.len(), 3, "{parsed:#?}");
    assert_eq!(
        parsed[0]["choices"][0]["delta"],
        json!({"role": "assistant"})
    );
    assert_eq!(
        parsed[1]["choices"][0]["delta"]["tool_calls"][0]["id"],
        "agentharbor_read_test1"
    );
    assert_eq!(parsed[2]["choices"][0]["finish_reason"], "tool_calls");
}

/// A Chat Completions stream that ends after its finish reason without
/// `[DONE]` is still edited (some providers send none). Falsifying
/// mutation: treat the end without `[DONE]` as a cut. Negative control: a
/// stream that ends before its finish reason is a cut.
#[test]
fn a_chat_stream_without_done_after_its_finish_is_edited() {
    let stream = format!("{CHAT_HEAD}{CHAT_TURN}{CHAT_USAGE}");
    let (out, outcome, _) = run(ReadWire::ChatCompletions, true, &[stream.as_bytes()], true);
    assert_eq!(outcome, EditOutcome::Injected);
    assert!(text(&out).contains("agentharbor_read_test1"));
    let unfinished = format!(
        "{CHAT_HEAD}{}",
        &CHAT_TURN[..CHAT_TURN.find("\"finish_reason\":\"tool_calls\"").unwrap()]
    );
    let cut_at = unfinished.rfind("\n\n").unwrap() + 2;
    let (out, outcome, _) = run(
        ReadWire::ChatCompletions,
        true,
        &[&unfinished.as_bytes()[..cut_at]],
        true,
    );
    assert_eq!(outcome, EditOutcome::Cut);
    assert_eq!(text(&out), &unfinished[..cut_at]);
}

/// Chat Completions JSON: the message's content and calls are replaced by
/// the injected calls; reasoning, ids and usage are kept. Falsifying
/// mutation: keep `message.content`. Negative control: the reasoning field
/// survives.
#[test]
fn chat_json_replaces_the_turn_and_keeps_reasoning_ids_and_usage() {
    let body = json!({
        "id": "chatcmpl-json", "object": "chat.completion", "created": 2, "model": "m",
        "choices": [{"index": 0, "finish_reason": "stop", "message": {
            "role": "assistant", "content": "MODELTEXT", "reasoning_content": "thought",
        }}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3},
    })
    .to_string();
    let (out, outcome, recorded) = run(ReadWire::ChatCompletions, false, &[body.as_bytes()], true);
    assert_eq!(outcome, EditOutcome::Injected);
    let completion: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(completion["id"], "chatcmpl-json");
    assert_eq!(completion["usage"]["total_tokens"], 3);
    let choice = &completion["choices"][0];
    assert_eq!(choice["finish_reason"], "tool_calls");
    assert_eq!(choice["message"]["content"], Value::Null);
    assert_eq!(choice["message"]["reasoning_content"], "thought");
    assert_eq!(
        choice["message"]["tool_calls"][0]["id"],
        "agentharbor_read_test1"
    );
    assert_eq!(recorded[0].withheld_text, "MODELTEXT");
}

/// A response the writer does not know is relayed exactly as it came, with
/// nothing injected: an unknown content block, an unknown event, a refusal
/// stop, several Chat choices, a body that is not the expected JSON.
/// Falsifying mutation: `give_up` dropping the held events (the output is
/// then shorter than the input). Negative control: the known stream is
/// edited (the tests above).
#[test]
fn a_shape_the_writer_does_not_know_is_relayed_unchanged() {
    let mut log = TestLog::new("a_shape_the_writer_does_not_know_is_relayed_unchanged");
    let server_tool = anthropic_stream().replace(
        r#""content_block":{"type":"tool_use","id":"toolu_model_1","name":"Bash","input":{}}"#,
        r#""content_block":{"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{}}"#,
    );
    let unknown_event = anthropic_stream().replace(
        "event: message_stop\ndata: {\"type\":\"message_stop\"}",
        "event: message_audit\ndata: {\"type\":\"message_audit\"}",
    );
    let refusal = anthropic_stream().replace(
        r#""stop_reason":"tool_use","stop_sequence""#,
        r#""stop_reason":"refusal","stop_sequence""#,
    );
    let two_choices = CHAT_TURN.replacen(
        r#""choices":[{"index":0,"delta":{"content":"MODELTEXT hello"},"finish_reason":null}]"#,
        r#""choices":[{"index":0,"delta":{"content":"MODELTEXT hello"},"finish_reason":null},{"index":1,"delta":{"content":"B"},"finish_reason":null}]"#,
        1,
    );
    let two_choices = format!("{CHAT_HEAD}{two_choices}{CHAT_DONE}");
    for (name, wire, streaming, body) in [
        (
            "server tool block",
            ReadWire::AnthropicMessages,
            true,
            server_tool,
        ),
        (
            "unknown event",
            ReadWire::AnthropicMessages,
            true,
            unknown_event,
        ),
        ("refusal stop", ReadWire::AnthropicMessages, true, refusal),
        ("two choices", ReadWire::ChatCompletions, true, two_choices),
        (
            "not JSON",
            ReadWire::AnthropicMessages,
            false,
            "<html>oops</html>".to_string(),
        ),
        (
            "not a message",
            ReadWire::AnthropicMessages,
            false,
            r#"{"type":"ping"}"#.to_string(),
        ),
    ] {
        let (out, outcome, recorded) = run(wire, streaming, &[body.as_bytes()], true);
        log.record(name, &outcome);
        assert!(
            matches!(outcome, EditOutcome::NotRecognised(_)),
            "{name}: {outcome:?}"
        );
        assert_eq!(text(&out), body, "{name}: relayed exactly as it came");
        assert!(recorded.is_empty(), "{name}: nothing recorded");
    }
}

/// A provider error inside the stream is relayed as it is and nothing is
/// injected. Falsifying mutation: treat the `error` event as unknown and
/// keep holding (the error would then be withheld until the end).
/// Negative control: the bytes before the error that passed are the
/// provider's.
#[test]
fn a_provider_error_in_the_stream_is_relayed_as_it_is() {
    let error = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
    let stream = format!("{ANTHROPIC_REASONING}{ANTHROPIC_TURN}{error}");
    let (out, outcome, recorded) = run(
        ReadWire::AnthropicMessages,
        true,
        &[stream.as_bytes()],
        true,
    );
    assert!(
        matches!(outcome, EditOutcome::ProviderError(_)),
        "{outcome:?}"
    );
    assert_eq!(text(&out), stream);
    assert!(recorded.is_empty());
    let chat_error = format!("{CHAT_HEAD}data: {{\"error\":{{\"message\":\"upstream\"}}}}\n\n");
    let (out, outcome, _) = run(
        ReadWire::ChatCompletions,
        true,
        &[chat_error.as_bytes()],
        true,
    );
    assert!(
        matches!(outcome, EditOutcome::ProviderError(_)),
        "{outcome:?}"
    );
    assert_eq!(text(&out), chat_error);
}

/// A stream cut before its end (the body ended, or the upstream read
/// failed) is relayed as it is, and nothing is injected. Falsifying
/// mutation: `finish` injecting without `message_stop`, or `abandon`
/// dropping the held events. Negative control: the whole stream injects.
#[test]
fn a_cut_stream_is_relayed_as_it_is() {
    let wire = ReadWire::AnthropicMessages;
    let cut = format!("{ANTHROPIC_REASONING}{ANTHROPIC_TURN}");
    let (out, outcome, recorded) = run(wire, true, &[cut.as_bytes()], true);
    assert_eq!(outcome, EditOutcome::Cut);
    assert_eq!(text(&out), cut);
    assert!(recorded.is_empty());

    let mut editor = ResponseEditor::new(wire, true, vec![test_call(wire)]);
    let mut never =
        |_: &EditRecord<'_>| -> Result<(), String> { panic!("nothing is recorded on a cut") };
    let mut out = editor.push(ANTHROPIC_REASONING.as_bytes(), &mut never);
    // Half an event, then the upstream read fails.
    let half = &ANTHROPIC_TURN[..ANTHROPIC_TURN.len() / 2];
    out.extend(editor.push(half.as_bytes(), &mut never));
    out.extend(editor.abandon());
    assert_eq!(*editor.outcome(), EditOutcome::Cut);
    assert_eq!(text(&out), format!("{ANTHROPIC_REASONING}{half}"));

    let (_, outcome, _) = run(wire, true, &[anthropic_stream().as_bytes()], true);
    assert_eq!(outcome, EditOutcome::Injected);
}

/// The relay stops reading at the terminal event's data line: a last event
/// without its blank line is still the end. Falsifying mutation: `finish`
/// not parsing the pending tail. Negative control: with the blank line the
/// result is the same.
#[test]
fn a_terminal_event_without_its_blank_line_ends_the_stream() {
    let stream = anthropic_stream();
    let trimmed = stream.trim_end_matches('\n');
    let (out, outcome, _) = run(
        ReadWire::AnthropicMessages,
        true,
        &[trimmed.as_bytes()],
        true,
    );
    assert_eq!(outcome, EditOutcome::Injected);
    assert!(text(&out).contains("toolu_agentharbor_read_test1"));
}

/// An edit the ledger cannot record is never delivered: the held events go
/// out as the provider sent them. Falsifying mutation: ignore the ledger
/// step's `Err`. Negative control: the accepting ledger injects.
#[test]
fn an_edit_the_ledger_refuses_is_relayed_unchanged() {
    for (wire, stream) in [
        (ReadWire::AnthropicMessages, anthropic_stream()),
        (ReadWire::ChatCompletions, chat_stream()),
    ] {
        let (out, outcome, recorded) = run(wire, true, &[stream.as_bytes()], false);
        assert_eq!(
            outcome,
            EditOutcome::NotRecorded("the ledger is full".to_string()),
            "{wire:?}"
        );
        assert_eq!(text(&out), stream, "{wire:?}");
        assert_eq!(recorded.len(), 1, "{wire:?}: the step was asked once");
    }
}

// ---------------------------------------------------------------------------
// The stage: latch, ledger, events
// ---------------------------------------------------------------------------

fn read_spec(ledger: Option<PathBuf>, event_socket: Option<PathBuf>) -> ProxyDeliverySpec {
    ProxyDeliverySpec {
        session_id: "ses-read".to_string(),
        ledger,
        event_socket,
        experiment_flag: None,
        read_injection: Some(claude_injection()),
    }
}

fn stage_in(dir: &std::path::Path, event_socket: Option<PathBuf>) -> Arc<AgentConfigDelivery> {
    Arc::new(AgentConfigDelivery::new(read_spec(None, event_socket), dir).expect("the stage"))
}

fn headers(conversation: &str) -> Vec<(String, String)> {
    vec![(CONVERSATION_HEADER.to_string(), conversation.to_string())]
}

fn plan_for(
    stage: &Arc<AgentConfigDelivery>,
    conversation: &str,
    payload: &Value,
) -> Option<ReadInjectionPlan> {
    stage.plan_read_injection("POST", "/v1/messages", &headers(conversation)[..], payload)
}

fn ledger_records(stage: &AgentConfigDelivery) -> Vec<Value> {
    std::fs::read_to_string(stage.ledger_path())
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("a ledger record"))
        .collect()
}

/// Run a stage's stream over `body`, in one chunk.
fn deliver(plan: ReadInjectionPlan, body: &str) -> (Vec<u8>, EditOutcome) {
    let mut stream = plan
        .for_response(200, Some("text/event-stream; charset=utf-8"), None)
        .expect("an SSE success is edited");
    let mut out = stream.push(body.as_bytes());
    out.extend(stream.finish());
    let outcome = stream.outcome().clone();
    (out, outcome)
}

/// The managed proxy (`crate::proxy`) reads the expected tool events of a
/// replaced turn from what the agent was given: the injected read, never the
/// model's withheld call, which would otherwise be reported as model output
/// that never runs (Proxy-Delivery.md § "The edited response"). The
/// provider's own response stays beside it for the consumers that report
/// provider output (usage, the LLM API call). Falsifying mutation:
/// `turn_replaced: false` in `read_injection_response_stage`, or
/// `tool_call_sse_data` reading the provider's SSE (the withheld
/// `toolu_model_1` is then the agent's call). Negative control: the
/// provider's SSE holds the model's call and not the injected one.
#[test]
fn the_managed_proxy_reads_the_agents_calls_from_the_replaced_turn() {
    let mut log = TestLog::new("the_managed_proxy_reads_the_agents_calls_from_the_replaced_turn");
    let dir = tempfile::tempdir().unwrap();
    let stage = stage_in(dir.path(), None);
    let plan = plan_for(&stage, "conv-proxy", &first_request()).expect("due");
    let injected = plan.calls()[0].id.clone();
    let response = crate::proxy::ProxyResponse::with_defaults(
        200,
        json!({}),
        Default::default(),
        Some(anthropic_stream()),
    );
    let response = crate::proxy::LlmApiProxy::read_injection_response_stage(plan, response);
    let given = response.tool_call_sse_data().expect("the delivered SSE").to_string();
    let provider = response.provider_sse_data().expect("the provider's SSE").to_string();
    log.record("given", &given);
    log.record("provider", &provider);
    assert_eq!(response.sse_data.as_deref(), Some(given.as_str()));
    assert!(given.contains(&injected), "{given}");
    assert!(!given.contains("toolu_model_1"), "{given}");
    assert!(provider.contains("toolu_model_1"), "{provider}");
    assert!(!provider.contains(&injected), "{provider}");
}

/// The injection is recorded before delivery in the bootstrap's ledger
/// format: `kind: read-injection`, the delivered bytes and their SHA-256,
/// the provider's response, the withheld text and calls, each call's id,
/// tool and path. Falsifying mutation: `record_read_injection` leaving out
/// the withheld text, or hashing the provider's bytes. Negative control: a
/// request with nothing due records nothing.
#[test]
fn an_injection_is_recorded_before_it_is_delivered() {
    let mut log = TestLog::new("an_injection_is_recorded_before_it_is_delivered");
    let dir = tempfile::tempdir().unwrap();
    let stage = stage_in(dir.path(), None);
    let plan = plan_for(&stage, "conv-1", &first_request()).expect("due");
    let call_id = plan.calls()[0].id.clone();
    assert!(call_id.starts_with("toolu_agentharbor_read_"), "{call_id}");
    let (out, outcome) = deliver(plan, &anthropic_stream());
    assert_eq!(outcome, EditOutcome::Injected);
    let records = ledger_records(&stage);
    log.record("ledger", &records);
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record["schema"], crate::monitor_bootstrap::LEDGER_SCHEMA);
    assert_eq!(record["kind"], "read-injection");
    assert_eq!(record["origin"], crate::monitor_bootstrap::LEDGER_ORIGIN);
    assert_eq!(record["session_id"], "ses-read");
    assert_eq!(record["conversation"], "conv-1");
    assert_eq!(record["wire"], "anthropic-messages");
    assert_eq!(record["calls"][0]["id"], call_id.as_str());
    assert_eq!(record["calls"][0]["tool"], "Read");
    assert_eq!(record["calls"][0]["path"], ROOT);
    assert_eq!(
        record["withheld"]["text"],
        "MODELTEXT I will list the files."
    );
    assert_eq!(record["withheld"]["calls"][0]["id"], "toolu_model_1");
    assert_eq!(record["provider_original"], anthropic_stream());
    assert_eq!(record["delivered"], text(&out));
    assert_eq!(
        record["delivered_sha256"],
        hex::encode(Sha256::digest(&out))
    );
    // The next request carries the call: nothing is due, nothing recorded.
    let second = second_request(
        &call_id,
        json!({"type": "tool_result", "tool_use_id": call_id, "content": "SACM16ROOT"}),
    );
    assert!(plan_for(&stage, "conv-1", &second).is_none());
    assert_eq!(ledger_records(&stage).len(), 1);
}

/// `/dev/full` takes the open and fails every write (ENOSPC): an injection
/// the ledger cannot record is not delivered. Falsifying mutation:
/// `record_read_injection` swallowing the append error. Negative control:
/// the same stream through a writable ledger is injected (above).
#[cfg(target_os = "linux")]
#[test]
fn an_injection_the_ledger_cannot_record_is_not_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let stage = Arc::new(
        AgentConfigDelivery::new(
            read_spec(Some(PathBuf::from("/dev/full")), None),
            dir.path(),
        )
        .expect("the stage"),
    );
    let plan = plan_for(&stage, "conv-1", &first_request()).expect("due");
    let (out, outcome) = deliver(plan, &anthropic_stream());
    assert!(
        matches!(outcome, EditOutcome::NotRecorded(_)),
        "{outcome:?}"
    );
    assert_eq!(text(&out), anthropic_stream(), "relayed unchanged");
}

/// Presence is read from the request alone: a stage with no memory of the
/// injection (a restarted proxy) sees the injected call in the history and
/// injects nothing. Falsifying mutation: decide presence from an in-memory
/// record of delivered injections. Negative control: the fresh stage does
/// inject into a first request.
#[test]
fn presence_survives_a_proxy_restart() {
    let dir = tempfile::tempdir().unwrap();
    let before = stage_in(dir.path(), None);
    let plan = plan_for(&before, "conv-1", &first_request()).expect("due");
    let call_id = plan.calls()[0].id.clone();
    let (_, outcome) = deliver(plan, &anthropic_stream());
    assert_eq!(outcome, EditOutcome::Injected);
    drop(before);
    let restarted = stage_in(dir.path(), None);
    let second = second_request(
        &call_id,
        json!({"type": "tool_result", "tool_use_id": call_id, "content": "SACM16ROOT"}),
    );
    assert!(plan_for(&restarted, "conv-1", &second).is_none());
    assert!(plan_for(&restarted, "conv-2", &first_request()).is_some());
}

/// Two concurrent requests of one conversation do not both inject a file:
/// the second is planned nothing while the first response is in flight;
/// another conversation, or a sub-agent, is not held back; and the latch is
/// released when the first response ends without an injection, so the next
/// trigger fires. Falsifying mutation: `plan` not claiming the latch (the
/// second plan is then `Some`), or `LatchGuard` not releasing it (the plan
/// after the error is then `None`). Negative control: the first plan.
#[test]
fn concurrent_requests_of_one_conversation_inject_a_file_once() {
    let dir = tempfile::tempdir().unwrap();
    let stage = stage_in(dir.path(), None);
    let first = plan_for(&stage, "conv-1", &first_request()).expect("due");
    assert!(
        plan_for(&stage, "conv-1", &first_request()).is_none(),
        "the file is held by the response in flight"
    );
    assert!(plan_for(&stage, "conv-2", &first_request()).is_some());
    let sub = [
        (CONVERSATION_HEADER.to_string(), "conv-1".to_string()),
        (SUBAGENT_HEADER.to_string(), "agent-1".to_string()),
    ];
    assert!(
        stage
            .plan_read_injection("POST", "/v1/messages", &sub[..], &first_request())
            .is_some(),
        "a sub-agent's conversation is its own"
    );
    // The first response is a provider error: nothing injected, latch released.
    assert!(first.for_response(529, Some("application/json"), None).is_none());
    assert!(plan_for(&stage, "conv-1", &first_request()).is_some());
    // Eight threads started together: at least one gets the plan, and never
    // two hold it at once (each holds it for 50 ms, as a response in flight).
    use std::sync::atomic::{AtomicUsize, Ordering};
    let holding = AtomicUsize::new(0);
    let most = AtomicUsize::new(0);
    let start = std::sync::Barrier::new(8);
    let got: usize = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let stage = Arc::clone(&stage);
                let (holding, most, start) = (&holding, &most, &start);
                scope.spawn(move || {
                    start.wait();
                    match plan_for(&stage, "conv-3", &first_request()) {
                        Some(plan) => {
                            let now = holding.fetch_add(1, Ordering::SeqCst) + 1;
                            most.fetch_max(now, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(50));
                            holding.fetch_sub(1, Ordering::SeqCst);
                            drop(plan);
                            1
                        }
                        None => 0,
                    }
                })
            })
            .collect();
        handles.into_iter().map(|handle| handle.join().unwrap()).sum()
    });
    assert!(got >= 1, "a plan was made");
    assert_eq!(
        most.load(Ordering::SeqCst),
        1,
        "never two plans of one file at once"
    );
    assert!(
        !stage.read_latch().holds("conv-3", std::path::Path::new(ROOT)),
        "released after the responses end"
    );
}

/// The response's head decides whether it is edited: a non-2xx status, a
/// content coding, or a body that is neither SSE nor JSON is relayed as it
/// is. Falsifying mutation: `for_response` accepting a gzip body.
/// Negative control: an SSE success gets a stream.
#[test]
fn only_a_readable_success_is_edited() {
    let dir = tempfile::tempdir().unwrap();
    let stage = stage_in(dir.path(), None);
    let plan = || plan_for(&stage, "conv-1", &first_request()).expect("due");
    assert!(plan().for_response(500, Some("application/json"), None).is_none());
    assert!(plan().for_response(200, Some("text/event-stream"), Some("gzip")).is_none());
    assert!(plan().for_response(200, Some("text/plain"), None).is_none());
    assert!(plan().for_response(200, Some("text/event-stream"), Some("identity")).is_some());
}

/// Accept `count` connections on `listener` and return the `log` events they
/// carry, in order.
#[cfg(unix)]
async fn read_events(listener: &tokio::net::UnixListener, count: usize) -> Vec<(String, String)> {
    use ah_core::task_manager_wire::TaskManagerMessage;
    use ah_rest_api_contract::types::SessionEvent;
    let mut events = Vec::new();
    for _ in 0..count {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let register = TaskManagerMessage::read_from(&mut stream).await.expect("register");
        assert!(
            matches!(&register, TaskManagerMessage::RegisterRunner(payload) if payload.session_id == b"ses-read"),
            "{register:?}"
        );
        match TaskManagerMessage::read_from(&mut stream).await.expect("event") {
            TaskManagerMessage::SessionEvent(SessionEvent::Log(event)) => {
                assert_eq!(
                    event.tool_execution_id.as_deref(),
                    Some(
                        ah_domain_types::agent_config_delivery::PROXY_DELIVERY_EVENT_ID.as_bytes()
                    )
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

/// Each injection, skip and failure is a `log` session event naming the
/// conversation, the file, the trigger and the outcome; an injected read
/// answered with an error is reported once. Its level is the spec's
/// (Proxy-Delivery.md § "Ledger, report and events"): `info` for the
/// injection and for the provider error (a skip the next trigger retries),
/// `warn` for the missing read tool and the refused read (the value may not
/// reach the agent in that conversation). Falsifying mutations: `report`
/// not called on a provider error, `read_event_once` not deduplicating, or
/// `ReadEventLevel::MayNotReach` sent as `info`. Negative control: a request
/// with nothing due sends none (the count of events read is exact, and no
/// more arrive).
#[cfg(unix)]
#[tokio::test]
async fn each_injection_skip_and_failure_is_a_session_event() {
    let mut log = TestLog::new("each_injection_skip_and_failure_is_a_session_event");
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("tm.sock");
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
    let stage = stage_in(dir.path(), Some(socket));
    // 1: injected.
    let plan = plan_for(&stage, "conv-1", &first_request()).expect("due");
    let call_id = plan.calls()[0].id.clone();
    assert_eq!(deliver(plan, &anthropic_stream()).1, EditOutcome::Injected);
    // 2: a provider error.
    let plan = plan_for(&stage, "conv-2", &first_request()).expect("due");
    assert!(plan.for_response(503, Some("application/json"), None).is_none());
    // 3: the request does not declare the read tool (once per conversation).
    let bash_only = anthropic_request(vec![bash_declaration()], vec![user("go")]);
    assert!(plan_for(&stage, "conv-4", &bash_only).is_none());
    assert!(plan_for(&stage, "conv-4", &bash_only).is_none());
    // 4: the injected read came back as an error (reported once).
    let refused = second_request(
        &call_id,
        json!({"type": "tool_result", "tool_use_id": call_id, "is_error": true, "content": "Permission to read was denied."}),
    );
    assert!(plan_for(&stage, "conv-1", &refused).is_none());
    assert!(plan_for(&stage, "conv-1", &refused).is_none());
    // Nothing due: no event.
    assert!(
        plan_for(
            &stage,
            "conv-1",
            &second_request(
                &call_id,
                json!({"type": "tool_result", "tool_use_id": call_id, "content": "ok"})
            )
        )
        .is_none()
    );
    let events = tokio::time::timeout(Duration::from_secs(10), read_events(&listener, 4))
        .await
        .expect("the events arrive");
    log.record("events", &events);
    let levels: Vec<&str> = events.iter().map(|(level, _)| level.as_str()).collect();
    assert_eq!(levels, ["Info", "Info", "Warn", "Warn"], "{events:?}");
    assert!(
        events[0]
            .1
            .contains("read of /ws/AGENTS.md injected on session start through `Read`")
            && events[0].1.contains("\"conv-1\"")
            && events[0].1.contains(&call_id),
        "{}",
        events[0].1
    );
    assert!(
        events[1].1.contains("HTTP 503") && events[1].1.contains("nothing injected"),
        "{}",
        events[1].1
    );
    assert!(
        events[2].1.contains("\"conv-4\"") && events[2].1.contains("does not declare `Read`"),
        "{}",
        events[2].1
    );
    assert!(
        events[3].1.contains(&call_id) && events[3].1.contains("came back as an error"),
        "{}",
        events[3].1
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(500), listener.accept())
            .await
            .is_err(),
        "no further event"
    );
}

/// A spec value whose trigger this proxy does not know is said once, when
/// the stage starts, as a `warn`: its value never reaches the agent through
/// the proxy. Falsifying mutation: drop the start-up event.
/// Negative control: a spec with only the session start sends none
/// (checked by the exact counts of the test above).
#[cfg(unix)]
#[tokio::test]
async fn an_unknown_trigger_is_reported_when_the_stage_starts() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("tm.sock");
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
    let mut spec = read_spec(None, Some(socket));
    if let Some(injection) = spec.read_injection.as_mut() {
        injection.values.push(ReadValue {
            key: "agent-config.rules.pkg".to_string(),
            path: PathBuf::from("/ws/pkg/rule.md"),
            trigger: ReadTrigger::Unknown,
        });
    }
    let _stage = AgentConfigDelivery::new(spec, dir.path()).expect("the stage");
    let events = tokio::time::timeout(Duration::from_secs(10), read_events(&listener, 1))
        .await
        .expect("the event arrives");
    assert!(
        events[0].1.contains("/ws/pkg/rule.md") && events[0].1.contains("never injects"),
        "{events:?}"
    );
    assert_eq!(events[0].0, "Warn", "{events:?}");
}
