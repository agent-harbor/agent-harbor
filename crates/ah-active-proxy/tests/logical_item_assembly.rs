// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Active Proxy M2a verification: provider-neutral logical items assembled
//! from non-streaming JSON and SSE bodies of every JSON/SSE wire format the
//! LLM API proxy intercepts.
//!
//! Fixtures (`tests/fixtures/`) reproduce the documented provider wire shapes
//! byte for byte in style: OpenAI Chat Completions chunks with `obfuscation`,
//! `service_tier`, a usage-only chunk and `[DONE]`; OpenAI Responses events
//! with `event:` lines, `sequence_number`, reasoning, message, function-call,
//! and `custom_tool_call` items and the full `response.completed` echo;
//! Anthropic Messages with thinking/signature deltas, `ping`, and
//! `input_json_delta` fragments; Gemini `streamGenerateContent?alt=sse` with
//! CRLF event delimiters (applied at load time because the repository stores
//! text with LF), `thoughtSignature`, and parallel `functionCall` parts. The
//! JSON and SSE fixture of each format describe the same response. Every
//! OpenAI and Anthropic event is additionally deserialized through the
//! provider SDK types llm-api-proxy already depends on
//! (`fixtures_deserialize_through_provider_sdk_types`), so the corpus cannot
//! drift into shapes a provider never emits.
//!
//! Transports (M2c): JSON bodies and SSE byte streams; the same bodies in
//! HTTP/2 DATA frames, served and read by the real `h2` 0.4 stack the MITM
//! runs (`tests/support/h2_wire.rs`); and OpenAI Responses over WebSocket,
//! one event per message, framed into arbitrarily fragmented RFC 6455
//! frames and reassembled by tungstenite 0.24, the MITM's WebSocket stack
//! (`tests/support/ws_wire.rs`). No WebSocket or HTTP/2 capture exists in the
//! repository; the WebSocket messages are the Responses fixture's events in
//! the documented Codex `responses_websockets` shape (one JSON event per text
//! message, no SSE framing, several responses per connection), as served by
//! `handle_openai_responses_websocket` in `crates/llm-api-proxy/src/main.rs`.

use std::collections::BTreeSet;
use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_active_proxy::{
    AbortCause, AssemblyEvent, AssemblyLimits, FileWriteShape, FrameCarrier, FrameKind,
    FrameRecord, Http2End, Http2ResponseSource, ItemAssembler, ItemFailure, ItemFailureKind,
    ItemRef, ItemSelection, LifecycleKind, LimitKind, LimitViolation, LogicalItem, MessageKind,
    ReleaseGate, RepresentationRole, StreamFailureKind, ToolInput, Transport, WireFormat,
};
use tungstenite::Message;

#[path = "support/h2_wire.rs"]
mod h2_wire;
#[path = "support/ws_wire.rs"]
mod ws_wire;

use h2_wire::Wire;

type TestResult = Result<(), Box<dyn Error>>;

// ----------------------------------------------------------------- fixtures

const WRITE_CONTENT: &str =
    "pub fn greet(name: &str) -> String {\n    format!(\"Héllo, {name} ✓\")\n}\n";
const WRITE_PATH: &str = "/workspace/app/src/greeting.rs";
const SHELL_COMMAND: &str = "ls -la src && grep -rn \"TODO\" src | head -20";
const TEXT: &str = "I'll inspect the sources and add the greeting helper.";
const PATCH: &str = "*** Begin Patch\n*** Add File: src/greeting.rs\n+pub fn greet(name: &str) -> String {\n+    format!(\"Héllo, {name} ✓\")\n+}\n*** End Patch\n";

/// Expected tool call: call id (Gemini's public API sends none) and name.
type ExpectedTool = (Option<&'static str>, &'static str);

struct Fixture {
    name: &'static str,
    format: WireFormat,
    transport: Transport,
    raw: &'static [u8],
    crlf: bool,
    tools: &'static [ExpectedTool],
    texts: usize,
}

/// One fragmentation corpus entry: a fixture or a variant derived from one.
struct CorpusEntry {
    name: &'static str,
    format: WireFormat,
    transport: Transport,
    input: Vec<u8>,
    tools: &'static [ExpectedTool],
    texts: usize,
}

const CHAT_TOOLS: &[ExpectedTool] = &[
    (Some("call_Qw3PnVb8XkT2rM5sLd9hJf1Z"), "shell"),
    (Some("call_H7cLz2QmVn4Rk8TsWy1pBx6D"), "write_file"),
];
const RESPONSES_TOOLS: &[ExpectedTool] = &[
    (Some("call_V2mK8pQ4sX7nR1tY5wZ9bC3d"), "shell"),
    (Some("call_N6hJ2rT8vL4pQ0sW3yB7cF1g"), "update_plan"),
    (Some("call_T9kP3wM6xR0vN2sQ8zD4fH5j"), "apply_patch"),
];
const RESPONSES_INTERLEAVED_TOOLS: &[ExpectedTool] = &[
    (Some("call_N6hJ2rT8vL4pQ0sW3yB7cF1g"), "update_plan"),
    (Some("call_V2mK8pQ4sX7nR1tY5wZ9bC3d"), "shell"),
];
const ANTHROPIC_TOOLS: &[ExpectedTool] = &[
    (Some("toolu_01Hq7VnK3mX9pL2rT6wY4zB8"), "Bash"),
    (Some("toolu_01Rz4MpW8nQ2kV6tX1yC5sD3"), "Write"),
];
const GEMINI_TOOLS: &[ExpectedTool] = &[(None, "run_shell_command"), (None, "write_file")];

macro_rules! fixture {
    ($file:literal) => {
        include_bytes!(concat!("fixtures/", $file))
    };
}

const FIXTURES: &[Fixture] = &[
    Fixture {
        name: "openai_chat_tools.sse",
        format: WireFormat::OpenAiChatCompletions,
        transport: Transport::Sse,
        raw: fixture!("openai_chat_tools.sse"),
        crlf: false,
        tools: CHAT_TOOLS,
        texts: 1,
    },
    Fixture {
        name: "openai_chat_tools.json",
        format: WireFormat::OpenAiChatCompletions,
        transport: Transport::Json,
        raw: fixture!("openai_chat_tools.json"),
        crlf: false,
        tools: CHAT_TOOLS,
        texts: 1,
    },
    Fixture {
        name: "openai_chat_interleaved.sse",
        format: WireFormat::OpenAiChatCompletions,
        transport: Transport::Sse,
        raw: fixture!("openai_chat_interleaved.sse"),
        crlf: false,
        tools: CHAT_TOOLS,
        texts: 0,
    },
    Fixture {
        name: "openai_responses_tools.sse",
        format: WireFormat::OpenAiResponses,
        transport: Transport::Sse,
        raw: fixture!("openai_responses_tools.sse"),
        crlf: false,
        tools: RESPONSES_TOOLS,
        texts: 1,
    },
    Fixture {
        name: "openai_responses_tools.json",
        format: WireFormat::OpenAiResponses,
        transport: Transport::Json,
        raw: fixture!("openai_responses_tools.json"),
        crlf: false,
        tools: RESPONSES_TOOLS,
        texts: 1,
    },
    Fixture {
        name: "openai_responses_interleaved.sse",
        format: WireFormat::OpenAiResponses,
        transport: Transport::Sse,
        raw: fixture!("openai_responses_interleaved.sse"),
        crlf: false,
        tools: RESPONSES_INTERLEAVED_TOOLS,
        texts: 0,
    },
    Fixture {
        name: "anthropic_messages_tools.sse",
        format: WireFormat::AnthropicMessages,
        transport: Transport::Sse,
        raw: fixture!("anthropic_messages_tools.sse"),
        crlf: false,
        tools: ANTHROPIC_TOOLS,
        texts: 1,
    },
    Fixture {
        name: "anthropic_messages_tools.json",
        format: WireFormat::AnthropicMessages,
        transport: Transport::Json,
        raw: fixture!("anthropic_messages_tools.json"),
        crlf: false,
        tools: ANTHROPIC_TOOLS,
        texts: 1,
    },
    Fixture {
        name: "gemini_generate_content_tools.sse",
        format: WireFormat::GeminiGenerateContent,
        transport: Transport::Sse,
        raw: fixture!("gemini_generate_content_tools.sse"),
        crlf: true,
        tools: GEMINI_TOOLS,
        texts: 1,
    },
    Fixture {
        name: "gemini_generate_content_tools.json",
        format: WireFormat::GeminiGenerateContent,
        transport: Transport::Json,
        raw: fixture!("gemini_generate_content_tools.json"),
        crlf: false,
        tools: GEMINI_TOOLS,
        texts: 1,
    },
];

const ANTHROPIC_MAX_TOKENS: &[u8] = fixture!("anthropic_messages_max_tokens.sse");

fn fixture_named(name: &str) -> &'static Fixture {
    FIXTURES
        .iter()
        .find(|fixture| fixture.name == name)
        .unwrap_or_else(|| panic!("unknown fixture {name}"))
}

fn bytes_of(fixture: &Fixture) -> Vec<u8> {
    if fixture.crlf {
        crlf(fixture.raw)
    } else {
        fixture.raw.to_vec()
    }
}

/// Gemini delimits SSE lines with CRLF.
fn crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 8);
    for &byte in bytes {
        if byte == b'\n' {
            out.push(b'\r');
        }
        out.push(byte);
    }
    out
}

/// Gemini CLI's Code Assist endpoint wraps every chunk as
/// `{"response": <GenerateContentResponse>, "traceId": ...}`.
fn code_assist_envelope(sse: &[u8]) -> Vec<u8> {
    let text = std::str::from_utf8(sse).expect("fixture is UTF-8");
    let mut out = String::new();
    for block in text.split("\r\n\r\n").filter(|b| !b.is_empty()) {
        let data = block.strip_prefix("data: ").expect("Gemini block is one data line");
        out.push_str("data: {\"response\": ");
        out.push_str(data);
        out.push_str(",\"traceId\": \"4f1c0a9be2d37a58\",\"metadata\": {}}\r\n\r\n");
    }
    out.into_bytes()
}

/// The non-SSE `streamGenerateContent` form: every chunk in one JSON array.
fn gemini_stream_array(sse: &[u8]) -> Vec<u8> {
    let text = std::str::from_utf8(sse).expect("fixture is UTF-8");
    let chunks: Vec<&str> = text
        .split("\r\n\r\n")
        .filter_map(|block| block.strip_prefix("data: "))
        .collect();
    format!("[{}]", chunks.join(",\r\n")).into_bytes()
}

// ------------------------------------------------------------------ driving

fn assembler(format: WireFormat, transport: Transport, limits: AssemblyLimits) -> ItemAssembler {
    ItemAssembler::new(format, transport, limits, ItemSelection::ALL)
}

/// Feed `input` split at `cuts` (sorted, deduplicated positions), all at `now`.
fn run_cuts(
    format: WireFormat,
    transport: Transport,
    limits: AssemblyLimits,
    input: &[u8],
    cuts: &[usize],
    now: Instant,
) -> Vec<AssemblyEvent> {
    run_selected(
        format,
        transport,
        limits,
        ItemSelection::ALL,
        input,
        cuts,
        now,
    )
}

fn run_selected(
    format: WireFormat,
    transport: Transport,
    limits: AssemblyLimits,
    selection: ItemSelection,
    input: &[u8],
    cuts: &[usize],
    now: Instant,
) -> Vec<AssemblyEvent> {
    let mut assembler = ItemAssembler::new(format, transport, limits, selection);
    let mut events = Vec::new();
    let mut last = 0;
    for &cut in cuts.iter().chain(std::iter::once(&input.len())) {
        events.extend(assembler.push(&input[last..cut], now));
        last = cut;
    }
    events.extend(assembler.finish(now));
    events
}

fn run_whole(fixture: &Fixture, limits: AssemblyLimits, now: Instant) -> Vec<AssemblyEvent> {
    run_cuts(
        fixture.format,
        fixture.transport,
        limits,
        &bytes_of(fixture),
        &[],
        now,
    )
}

fn frames(events: &[AssemblyEvent]) -> Vec<&FrameRecord> {
    events
        .iter()
        .filter_map(|event| match event {
            AssemblyEvent::Frame(frame) => Some(frame),
            _ => None,
        })
        .collect()
}

fn completed(events: &[AssemblyEvent]) -> Vec<Arc<LogicalItem>> {
    events
        .iter()
        .filter_map(|event| match event {
            AssemblyEvent::ItemCompleted(item) => Some(item.clone()),
            _ => None,
        })
        .collect()
}

fn failures(events: &[AssemblyEvent]) -> Vec<ItemFailure> {
    events
        .iter()
        .filter_map(|event| match event {
            AssemblyEvent::ItemFailed(failure) => Some(failure.clone()),
            _ => None,
        })
        .collect()
}

fn tool_items(events: &[AssemblyEvent]) -> Vec<Arc<LogicalItem>> {
    completed(events)
        .into_iter()
        .filter(|item| item.tool_call().is_some())
        .collect()
}

/// Every received byte is accounted for by exactly one frame, in order.
fn assert_lossless(events: &[AssemblyEvent], input: &[u8]) -> TestResult {
    let mut offset = 0;
    let mut rebuilt = Vec::with_capacity(input.len());
    for frame in frames(events) {
        if frame.span.start != offset || frame.span.len() != frame.raw.len() as u64 {
            return Err(format!(
                "{} span {:?} does not continue at {offset}",
                frame.id, frame.span
            )
            .into());
        }
        offset = frame.span.end;
        rebuilt.extend_from_slice(&frame.raw);
    }
    if rebuilt != input {
        return Err(format!(
            "frames rebuild {} of {} input bytes",
            rebuilt.len(),
            input.len()
        )
        .into());
    }
    Ok(())
}

/// No item is both completed and failed, and no completed item is failed
/// later: a failed item is never handed onward.
fn assert_never_completed_after_failure(events: &[AssemblyEvent]) -> TestResult {
    let failed: BTreeSet<ItemRef> = failures(events).iter().map(|f| f.item).collect();
    for item in completed(events) {
        if failed.contains(&item.item_ref) {
            return Err(format!("{} was both completed and failed", item.item_ref).into());
        }
    }
    Ok(())
}

/// The completed tools match the fixture's expected ids and names in order,
/// and their arguments are the complete original documents.
fn assert_expected_tools(
    fixture_name: &str,
    events: &[AssemblyEvent],
    expected: &[ExpectedTool],
) -> TestResult {
    let tools = tool_items(events);
    for item in completed(events) {
        let expected_response = response_id_of(item.format);
        if item.identity.response_id.as_deref() != Some(expected_response) {
            return Err(format!(
                "{fixture_name}: {} response id {:?}",
                item.item_ref, item.identity.response_id
            )
            .into());
        }
    }
    let seen: Vec<(Option<&str>, &str)> = tools
        .iter()
        .map(|item| {
            let call = item.tool_call().expect("tool item");
            (item.identity.call_id.as_deref(), call.name.as_str())
        })
        .collect();
    if seen != expected {
        return Err(format!("{fixture_name}: tools {seen:?}, expected {expected:?}").into());
    }
    for item in &tools {
        let call = item.tool_call().expect("tool item");
        match &call.input {
            ToolInput::Json(arguments) => {
                let value = arguments.value().ok_or_else(|| {
                    format!("{fixture_name}: {} arguments do not parse", call.name)
                })?;
                let complete = match call.name.as_str() {
                    "shell" => {
                        value.pointer("/command/2").and_then(|v| v.as_str()) == Some(SHELL_COMMAND)
                    }
                    "Bash" | "run_shell_command" => {
                        value.pointer("/command").and_then(|v| v.as_str()) == Some(SHELL_COMMAND)
                    }
                    "write_file" | "Write" => {
                        value.pointer("/content").and_then(|v| v.as_str()) == Some(WRITE_CONTENT)
                            && value.pointer("/file_path").and_then(|v| v.as_str())
                                == Some(WRITE_PATH)
                    }
                    "update_plan" => {
                        value.pointer("/plan/1/status").and_then(|v| v.as_str()) == Some("pending")
                    }
                    other => return Err(format!("{fixture_name}: unexpected tool {other}").into()),
                };
                if !complete {
                    return Err(format!(
                        "{fixture_name}: {} arguments incomplete: {value}",
                        call.name
                    )
                    .into());
                }
            }
            ToolInput::Freeform { text } => {
                if text != PATCH {
                    return Err(format!("{fixture_name}: freeform input {text:?}").into());
                }
            }
        }
    }
    Ok(())
}

/// Provider response identifier of every fixture of a format.
fn response_id_of(format: WireFormat) -> &'static str {
    match format {
        WireFormat::OpenAiChatCompletions => "chatcmpl-CKq8vT3nWm2YxR7pLd4sHf9aJ1bZe",
        WireFormat::OpenAiResponses => "resp_68dd3a1f5e0c8191b7a2c4d6e8f0a1b30c9d2e4f6a8b0c1d",
        WireFormat::AnthropicMessages => "msg_01XyZ8kQ4mNpR7vT2wB5cD9f",
        WireFormat::GeminiGenerateContent => "hPbdaK6QM4GBz7IPkeaM4Qs",
    }
}

// ------------------------------------------------------------ random cuts

/// SplitMix64: a tiny deterministic generator so every run is reproducible.
struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

fn random_cuts(rng: &mut SplitMix, len: usize) -> Vec<usize> {
    // Mix sparse (a few large chunks) and dense (many tiny chunks) partitions.
    let count = match rng.below(3) {
        0 => 1 + rng.below(4),
        1 => 1 + rng.below(len / 64 + 1),
        _ => 1 + rng.below(len / 4 + 1),
    };
    let mut cuts: Vec<usize> = (0..count).map(|_| rng.below(len + 1)).collect();
    cuts.sort_unstable();
    cuts.dedup();
    cuts
}

// ------------------------------------------------------------------ logging

fn run_logged(test_name: &str, test: impl FnOnce(&mut File) -> TestResult) {
    let (mut log, path) = unique_log(test_name).expect("create unique test log");
    match catch_unwind(AssertUnwindSafe(|| test(&mut log))) {
        Ok(Ok(())) => {}
        Ok(Err(error)) => fail_with_log(log, &path, &format!("{error}")),
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "test panicked".to_owned());
            fail_with_log(log, &path, &message);
        }
    }
}

fn unique_log(test_name: &str) -> std::io::Result<(File, PathBuf)> {
    let directory =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-active-proxy");
    std::fs::create_dir_all(&directory)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let path = directory.join(format!("{test_name}-{}-{stamp}.log", std::process::id()));
    let log = File::options().write(true).create_new(true).open(&path)?;
    Ok((log, path))
}

fn fail_with_log(mut log: File, path: &std::path::Path, message: &str) -> ! {
    let _ = writeln!(log, "FAILED: {message}");
    let _ = log.flush();
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    panic!("{message}\nfull log: {} ({size} bytes)", path.display());
}

// ================================================================== tests

/// Equivalent tool calls split across arbitrary JSON, SSE, HTTP/2, and
/// WebSocket boundaries assemble into the same immutable logical item.
#[test]
fn test_logical_item_assembler_handles_arbitrary_fragmentation() {
    run_logged(
        "test_logical_item_assembler_handles_arbitrary_fragmentation",
        |log| {
            let now = Instant::now();
            let limits = AssemblyLimits::default();
            let mut rng = SplitMix(0x00A5_7E57_F4A6_0001);
            let gemini = fixture_named("gemini_generate_content_tools.sse");
            let envelope = code_assist_envelope(&bytes_of(gemini));
            let mut corpus: Vec<CorpusEntry> = FIXTURES
                .iter()
                .map(|f| CorpusEntry {
                    name: f.name,
                    format: f.format,
                    transport: f.transport,
                    input: bytes_of(f),
                    tools: f.tools,
                    texts: f.texts,
                })
                .collect();
            // Without `?alt=sse`, streamGenerateContent returns the same
            // chunks as one JSON array.
            corpus.push(CorpusEntry {
                name: "gemini_stream_array.json",
                format: WireFormat::GeminiGenerateContent,
                transport: Transport::Json,
                input: gemini_stream_array(&bytes_of(gemini)),
                tools: GEMINI_TOOLS,
                texts: 1,
            });
            corpus.push(CorpusEntry {
                name: "gemini_code_assist_envelope.sse",
                format: WireFormat::GeminiGenerateContent,
                transport: Transport::Sse,
                input: envelope,
                tools: GEMINI_TOOLS,
                texts: 1,
            });
            let mut total_runs = 0_usize;
            for entry in &corpus {
                let CorpusEntry {
                    name,
                    format,
                    transport,
                    input,
                    tools,
                    texts,
                } = entry;
                let reference = run_cuts(*format, *transport, limits, input, &[], now);
                assert_lossless(&reference, input)?;
                if !failures(&reference).is_empty() {
                    return Err(
                        format!("{name}: unexpected failures {:?}", failures(&reference)).into(),
                    );
                }
                assert_expected_tools(name, &reference, tools)?;
                let text_items: Vec<_> =
                    completed(&reference).into_iter().filter(|i| i.text().is_some()).collect();
                if text_items.len() != *texts
                    || text_items.iter().any(|i| i.text().map(|t| t.text.as_str()) != Some(TEXT))
                {
                    return Err(format!("{name}: text items {text_items:?}").into());
                }
                for item in completed(&reference) {
                    if item.representations.iter().any(|r| r.role == RepresentationRole::Echo) {
                        return Err(
                            format!("{name}: an echo became part of {}", item.item_ref).into()
                        );
                    }
                }

                let mut partitions: Vec<Vec<usize>> = Vec::new();
                // Every single split point for bodies small enough to enumerate,
                // otherwise every split point around each frame boundary.
                let boundaries: Vec<usize> =
                    frames(&reference).iter().map(|f| f.span.end as usize).collect();
                if input.len() <= 4096 {
                    partitions.extend((0..=input.len()).map(|cut| vec![cut]));
                } else {
                    for &boundary in &boundaries {
                        for cut in boundary.saturating_sub(3)..=(boundary + 3).min(input.len()) {
                            partitions.push(vec![cut]);
                        }
                    }
                }
                // One byte at a time.
                partitions.push((1..input.len()).collect());
                // Random partitions, sparse to dense.
                partitions.extend((0..160).map(|_| random_cuts(&mut rng, input.len())));

                for cuts in &partitions {
                    let events = run_cuts(*format, *transport, limits, input, cuts, now);
                    if events != reference {
                        return Err(
                            format!("{name}: cuts {cuts:?} changed the assembled events").into(),
                        );
                    }
                }
                total_runs += partitions.len();
                writeln!(
                    log,
                    "{name}: {} bytes, {} frames, {} partitions identical",
                    input.len(),
                    boundaries.len(),
                    partitions.len()
                )?;
            }

            total_runs += http2_half(&corpus, &mut rng, log)?;
            total_runs += websocket_half(&mut rng, log)?;

            // The same response over JSON and SSE yields equivalent items.
            for format in WireFormat::ALL {
                let json = FIXTURES
                    .iter()
                    .find(|f| f.format == format && f.transport == Transport::Json)
                    .ok_or("missing JSON fixture")?;
                let sse = FIXTURES
                    .iter()
                    .find(|f| f.format == format && f.transport == Transport::Sse)
                    .ok_or("missing SSE fixture")?;
                let json_items = completed(&run_whole(json, limits, now));
                let sse_items = completed(&run_whole(sse, limits, now));
                let mut json_sorted = json_items.clone();
                let mut sse_sorted = sse_items.clone();
                json_sorted.sort_by_key(|i| {
                    (i.identity.position.index, i.identity.position.content_index)
                });
                sse_sorted.sort_by_key(|i| {
                    (i.identity.position.index, i.identity.position.content_index)
                });
                if json_sorted.len() != sse_sorted.len()
                    || json_sorted.iter().zip(&sse_sorted).any(|(a, b)| !a.equivalent(b))
                {
                    return Err(format!("{format:?}: JSON items {json_sorted:#?} differ from SSE items {sse_sorted:#?}").into());
                }
                for item in json_sorted.iter().chain(&sse_sorted) {
                    if item.transport == Transport::Json
                        && item.representations.iter().any(|r| r.value_span.is_none())
                    {
                        return Err(format!(
                            "{format:?}: JSON item {} lacks an exact value span",
                            item.item_ref
                        )
                        .into());
                    }
                }
                // A file-write candidate is recognized identically from both.
                let shapes = FileWriteShape::builtin_agent_shapes();
                let json_writes: Vec<_> =
                    json_items.iter().filter_map(|i| i.file_write_candidate(&shapes)).collect();
                let sse_writes: Vec<_> =
                    sse_items.iter().filter_map(|i| i.file_write_candidate(&shapes)).collect();
                if format != WireFormat::OpenAiResponses {
                    let write = json_writes
                        .first()
                        .ok_or_else(|| format!("{format:?}: no file-write candidate"))?;
                    if write.content != WRITE_CONTENT
                        || write.path != WRITE_PATH
                        || sse_writes.len() != 1
                        || sse_writes[0].content != write.content
                    {
                        return Err(format!(
                            "{format:?}: file-write candidates {json_writes:?} / {sse_writes:?}"
                        )
                        .into());
                    }
                }
                writeln!(
                    log,
                    "{format:?}: {} JSON items equivalent to SSE items",
                    json_items.len()
                )?;
            }
            writeln!(log, "total fragmentation runs: {total_runs}")?;
            Ok(())
        },
    );
}

/// Trailers an HTTP/2 response may end with (RFC 9113 §8.1).
fn trailers() -> http::HeaderMap {
    let mut trailers = http::HeaderMap::new();
    trailers.insert(
        "x-upstream-duration-ms",
        http::HeaderValue::from_static("812"),
    );
    trailers
}

/// The HTTP/2 half: every corpus body served by a real `h2` server in DATA
/// frames split at each partition, ending with `END_STREAM` or with
/// trailers, read by a real `h2` client and fed to an
/// [`Http2ResponseSource`], yields exactly the events of the whole body —
/// the identical immutable items — and the source reports the stream end.
fn http2_half(
    corpus: &[CorpusEntry],
    rng: &mut SplitMix,
    log: &mut File,
) -> Result<usize, Box<dyn Error>> {
    let now = Instant::now();
    let limits = AssemblyLimits::default();
    let mut runs = 0;
    for (index, entry) in corpus.iter().enumerate() {
        let input = &entry.input;
        let reference = run_cuts(entry.format, entry.transport, limits, input, &[], now);
        let mut partitions: Vec<Vec<usize>> = vec![Vec::new()];
        for frame in frames(&reference) {
            let boundary = frame.span.end as usize;
            for cut in boundary.saturating_sub(1)..=(boundary + 1).min(input.len()) {
                partitions.push(vec![cut]);
            }
        }
        partitions.push((1..input.len()).collect());
        partitions.extend((0..24).map(|_| random_cuts(rng, input.len())));
        let mut data_frames = 0;
        for (number, cuts) in partitions.iter().enumerate() {
            let mut sent: Vec<Wire> = Vec::new();
            let mut last = 0;
            for &cut in cuts.iter().chain(std::iter::once(&input.len())) {
                if cut > last {
                    sent.push(Wire::Data(bytes::Bytes::copy_from_slice(&input[last..cut])));
                }
                last = cut;
            }
            let with_trailers = (index + number) % 2 == 1;
            if with_trailers {
                sent.push(Wire::Trailers(trailers()));
            }
            let received = h2_wire::transfer(&sent);
            data_frames += received.iter().filter(|w| matches!(w, Wire::Data(_))).count();
            let mut source =
                Http2ResponseSource::new(assembler(entry.format, entry.transport, limits));
            let events = h2_wire::feed(&mut source, &received, now);
            if events != reference {
                return Err(format!(
                    "{}: HTTP/2 DATA frames split at {cuts:?} changed the assembled events",
                    entry.name
                )
                .into());
            }
            let expected_end = if with_trailers {
                Http2End::Trailers(trailers())
            } else {
                Http2End::EndStream
            };
            if source.end() != Some(&expected_end) || !source.assembler().is_finished() {
                return Err(format!("{}: stream end {:?}", entry.name, source.end()).into());
            }
        }
        runs += partitions.len();
        writeln!(
            log,
            "{} over HTTP/2: {} partitions ({data_frames} DATA frames) identical",
            entry.name,
            partitions.len()
        )?;
    }
    Ok(runs)
}

/// Events of every response on one WebSocket connection: a new assembler
/// starts after each response's terminal event, as the proxy does when the
/// client sends its next `response.create`.
fn websocket_responses(format: WireFormat, messages: &[Message]) -> Vec<Vec<AssemblyEvent>> {
    let now = Instant::now();
    let mut responses: Vec<Vec<AssemblyEvent>> = Vec::new();
    let mut current: Option<ItemAssembler> = None;
    for message in messages {
        let assembler = current.get_or_insert_with(|| {
            responses.push(Vec::new());
            assembler(format, Transport::WebSocket, AssemblyLimits::default())
        });
        let events = assembler
            .push_websocket(message, now)
            .expect("a reader yields messages, never raw frames");
        let finished = assembler.is_finished();
        responses.last_mut().expect("current response").extend(events);
        if finished {
            current = None;
        }
    }
    if let Some(mut assembler) = current {
        responses.last_mut().expect("current response").extend(assembler.finish(now));
    }
    responses
}

/// The Codex warmup exchange that precedes the first real response on a
/// connection (`generate: false`).
fn warmup() -> Vec<Message> {
    vec![
        Message::text(
            r#"{"type":"response.created","sequence_number":0,"response":{"id":"resp_warmup","object":"response","status":"in_progress","output":[]}}"#,
        ),
        Message::text(
            r#"{"type":"response.completed","sequence_number":1,"response":{"id":"resp_warmup","object":"response","status":"completed","output":[],"usage":{"input_tokens":0,"output_tokens":0,"total_tokens":0}}}"#,
        ),
    ]
}

/// The structure of an item, independent of frame numbering.
fn item_shape(item: &LogicalItem) -> (String, Vec<(RepresentationRole, String)>) {
    (
        format!("{:?} {:?}", item.identity, item.body),
        item.representations.iter().map(|r| (r.role, r.pointer.clone())).collect(),
    )
}

/// The WebSocket half: every Responses fixture as one text message per
/// event, behind a warmup response on the same connection, with every
/// message fragmented into continuation frames at arbitrary payload offsets
/// and the frame bytes read in arbitrary chunks, yields exactly the events
/// of the unfragmented messages. Binary messages and pings injected between
/// fragments yield the same items, and the items equal the SSE items of the
/// same fixture in content, identifiers and every representation.
fn websocket_half(rng: &mut SplitMix, log: &mut File) -> Result<usize, Box<dyn Error>> {
    let mut runs = 0;
    for fixture in FIXTURES
        .iter()
        .filter(|f| f.format == WireFormat::OpenAiResponses && f.transport == Transport::Sse)
    {
        let payloads = sse_payloads(&bytes_of(fixture))?;
        let events: Vec<Message> = payloads.iter().map(|p| Message::text(p.clone())).collect();
        let mut connection = warmup();
        connection.extend(events.iter().cloned());
        let reference = websocket_responses(fixture.format, &connection);
        let [warm, response] = reference.as_slice() else {
            return Err(format!("{}: {} responses", fixture.name, reference.len()).into());
        };
        if !completed(warm).is_empty() || !failures(response).is_empty() {
            return Err(format!("{}: warmup items or failures", fixture.name).into());
        }
        assert_expected_tools(fixture.name, response, fixture.tools)?;
        for frame in frames(response) {
            if frame.carrier != FrameCarrier::Message(MessageKind::Text) {
                return Err(
                    format!("{}: {} carrier {:?}", fixture.name, frame.id, frame.carrier).into(),
                );
            }
        }
        let items = completed(response);
        if items.iter().any(|item| item.transport != Transport::WebSocket) {
            return Err(format!("{}: item transport", fixture.name).into());
        }
        // Each message whole; each message one byte per frame; random
        // fragmentation under random read splits; byte-at-a-time reads.
        let mut plans = vec!["whole", "byte frames", "byte reads"];
        plans.extend(std::iter::repeat_n("random", 48));
        let mut fragment_count = 0;
        for label in &plans {
            let mut fragments = |_: usize, length: usize| -> Vec<usize> {
                match *label {
                    "whole" | "byte reads" => Vec::new(),
                    "byte frames" => (1..length).collect(),
                    _ => random_cuts(rng, length),
                }
            };
            let wire = ws_wire::encode(&connection, &mut fragments, false);
            let reads = match *label {
                "whole" | "byte frames" => Vec::new(),
                "byte reads" => (1..wire.len()).collect(),
                _ => random_cuts(rng, wire.len()),
            };
            let received = ws_wire::decode(&wire, &reads);
            fragment_count += 1;
            if received != connection {
                return Err(
                    format!("{}: tungstenite reassembled other messages", fixture.name).into(),
                );
            }
            if websocket_responses(fixture.format, &received) != reference {
                return Err(format!(
                    "{}: {label} WebSocket fragmentation changed the assembled events",
                    fixture.name
                )
                .into());
            }
        }
        runs += fragment_count;
        // Binary messages and interleaved pings: the same items.
        let binary: Vec<Message> =
            connection.iter().map(|m| Message::binary(m.clone().into_data())).collect();
        let as_binary = websocket_responses(
            fixture.format,
            &ws_wire::decode(
                &ws_wire::encode(&binary, &mut |_, length| random_cuts(rng, length), false),
                &[],
            ),
        );
        let wire = ws_wire::encode(&connection, &mut |_, length| random_cuts(rng, length), true);
        let with_pings = ws_wire::decode(&wire, &random_cuts(rng, wire.len()));
        let pings = with_pings.iter().filter(|m| m.is_ping()).count();
        let pinged = websocket_responses(fixture.format, &with_pings);
        if completed(&as_binary[1]) != items {
            return Err(format!("{}: binary messages changed the items", fixture.name).into());
        }
        let shapes: Vec<_> = items.iter().map(|i| item_shape(i)).collect();
        let pinged_shapes: Vec<_> = completed(&pinged[1]).iter().map(|i| item_shape(i)).collect();
        let control = frames(&pinged[1]).iter().filter(|f| f.kind == FrameKind::Control).count()
            + frames(&pinged[0]).iter().filter(|f| f.kind == FrameKind::Control).count();
        if pinged_shapes != shapes || pings == 0 || control != pings {
            return Err(format!(
                "{}: interleaved pings ({pings}, {control} control frames) changed the items",
                fixture.name
            )
            .into());
        }
        // The same response over SSE: the same items, representation for
        // representation.
        let sse_items = completed(&run_whole(
            fixture,
            AssemblyLimits::default(),
            Instant::now(),
        ));
        let sse_shapes: Vec<_> = sse_items.iter().map(|i| item_shape(i)).collect();
        if sse_shapes != shapes || sse_items.iter().zip(&items).any(|(a, b)| !a.equivalent(b)) {
            return Err(format!("{}: WebSocket items differ from SSE items", fixture.name).into());
        }
        runs += 2;
        writeln!(
            log,
            "{} over WebSocket: {fragment_count} fragmentations identical, {} items equal to SSE, binary and {pings} interleaved pings",
            fixture.name,
            items.len()
        )?;
    }
    Ok(runs)
}

/// Interleaved parallel tool calls do not mix identifiers, arguments,
/// terminal events, or cancellation state.
#[test]
fn test_parallel_tool_items_are_buffered_independently() {
    run_logged(
        "test_parallel_tool_items_are_buffered_independently",
        |log| {
            let now = Instant::now();
            let limits = AssemblyLimits::default();

            // OpenAI Chat: fragments of two calls interleave, sometimes inside one
            // chunk in reverse index order.
            let chat = fixture_named("openai_chat_interleaved.sse");
            let events = run_whole(chat, limits, now);
            assert_expected_tools(chat.name, &events, CHAT_TOOLS)?;
            let items = tool_items(&events);
            let by_frame = frame_payloads(&events)?;
            let mut shared_frames = 0;
            for item in &items {
                let own_index = item.identity.position.index;
                for rep in &item.representations {
                    let payload = &by_frame[rep.frame.0 as usize];
                    if rep.role == RepresentationRole::Terminal {
                        if payload.pointer(&rep.pointer).and_then(|v| v.as_str())
                            != Some("tool_calls")
                        {
                            return Err(format!(
                                "{} terminal is not its finish_reason",
                                item.item_ref
                            )
                            .into());
                        }
                        continue;
                    }
                    let entry = rep.pointer.trim_end_matches("/function/arguments");
                    let index = payload.pointer(&format!("{entry}/index")).and_then(|v| v.as_u64());
                    if index != Some(u64::from(own_index)) {
                        return Err(format!(
                            "{} took a fragment of index {index:?}",
                            item.item_ref
                        )
                        .into());
                    }
                }
                let other =
                    items.iter().find(|o| o.item_ref != item.item_ref).ok_or("second call")?;
                if item.identity.call_id == other.identity.call_id {
                    return Err("parallel calls share a call id".into());
                }
                shared_frames += item
                    .representations
                    .iter()
                    .filter(|r| r.role == RepresentationRole::Delta)
                    .filter(|r| {
                        other
                            .representations
                            .iter()
                            .any(|o| o.frame == r.frame && o.role == RepresentationRole::Delta)
                    })
                    .count();
            }
            if shared_frames == 0 {
                return Err("fixture lost its chunks that carry both calls".into());
            }
            writeln!(
                log,
                "chat interleaved: {} items, {shared_frames} shared delta frames",
                items.len()
            )?;

            // OpenAI Responses: deltas alternate by item_id and the second call
            // completes first; each keeps its own done events and echo.
            let responses = fixture_named("openai_responses_interleaved.sse");
            let events = run_whole(responses, limits, now);
            assert_expected_tools(responses.name, &events, RESPONSES_INTERLEAVED_TOOLS)?;
            let by_frame = frame_payloads(&events)?;
            for item in tool_items(&events) {
                let own_id = item.identity.item_id.clone().ok_or("Responses item without id")?;
                let terminal: Vec<_> = item
                    .representations
                    .iter()
                    .filter(|r| r.role == RepresentationRole::Terminal)
                    .collect();
                for rep in &item.representations {
                    let payload = &by_frame[rep.frame.0 as usize];
                    let named = payload
                        .get("item_id")
                        .or_else(|| payload.pointer("/item/id"))
                        .and_then(|v| v.as_str());
                    if named != Some(own_id.as_str()) {
                        return Err(
                            format!("{own_id} carries a representation of {named:?}").into()
                        );
                    }
                }
                if terminal.is_empty()
                    || terminal.iter().any(|r| {
                        by_frame[r.frame.0 as usize]["type"] != "response.output_item.done"
                    })
                {
                    return Err(format!("{own_id} terminal events {terminal:?}").into());
                }
            }
            let echoes: Vec<_> = frames(&events)
                .into_iter()
                .flat_map(|f| {
                    f.carries
                        .iter()
                        .filter(|c| c.role == RepresentationRole::Echo)
                        .map(|c| (c.item, c.pointer.clone()))
                })
                .collect();
            if echoes.len() != 2 || echoes[0].0 == echoes[1].0 || echoes[0].1 == echoes[1].1 {
                return Err(format!("response.completed echoes {echoes:?}").into());
            }

            // Cancellation after one call finished: only the open call is
            // cancelled; the finished call keeps its complete arguments.
            let input = bytes_of(responses);
            let reference = run_whole(responses, limits, now);
            let first_done = tool_items(&reference)[0].clone();
            let done_frame = first_done.representations.last().ok_or("no representation")?.frame;
            let cut = frames(&reference)[done_frame.0 as usize].span.end as usize;
            let mut assembler = assembler(responses.format, responses.transport, limits);
            let mut events = assembler.push(&input[..cut], now);
            events.extend(assembler.abort(AbortCause::DownstreamDisconnect));
            let finished = tool_items(&events);
            let cancelled = failures(&events);
            if finished.len() != 1 || finished[0] != first_done {
                return Err(format!("abort changed the finished call: {finished:?}").into());
            }
            if cancelled.len() != 1
                || cancelled[0].kind
                    != (ItemFailureKind::Cancelled {
                        cause: AbortCause::DownstreamDisconnect,
                    })
                || cancelled[0].identity.call_id.as_deref() != Some("call_V2mK8pQ4sX7nR1tY5wZ9bC3d")
            {
                return Err(format!("cancellation state {cancelled:?}").into());
            }
            assert_lossless(&events, &input[..cut])?;

            // Anthropic: the provider's max_tokens cut belongs to the last block
            // only; the earlier parallel call is proven complete by the next
            // block's start.
            let events = run_cuts(
                WireFormat::AnthropicMessages,
                Transport::Sse,
                limits,
                ANTHROPIC_MAX_TOKENS,
                &[],
                now,
            );
            assert_expected_tools(
                "anthropic_messages_max_tokens.sse",
                &events,
                &ANTHROPIC_TOOLS[..1],
            )?;
            let failed = failures(&events);
            if failed.len() != 1
                || failed[0].identity.call_id.as_deref()
                    != Some(ANTHROPIC_TOOLS[1].0.unwrap_or_default())
                || !matches!(&failed[0].kind, ItemFailureKind::Truncated { detail } if detail.contains("max_tokens"))
            {
                return Err(format!("max_tokens failure {failed:?}").into());
            }
            assert_never_completed_after_failure(&events)?;

            // Gemini: parallel functionCall parts in one frame are two items with
            // distinct pointers into the same frame.
            let gemini = fixture_named("gemini_generate_content_tools.sse");
            let events = run_whole(gemini, limits, now);
            let calls = tool_items(&events);
            let pointers: Vec<_> = calls
                .iter()
                .map(|i| {
                    (
                        i.representations[0].frame,
                        i.representations[0].pointer.clone(),
                    )
                })
                .collect();
            if pointers.len() != 2
                || pointers[0].0 != pointers[1].0
                || pointers[0].1 == pointers[1].1
            {
                return Err(format!("Gemini parallel call pointers {pointers:?}").into());
            }

            // A reused call_id fails only the second call.
            let text = String::from_utf8(bytes_of(responses))?;
            let reused = text.replace(
                "call_N6hJ2rT8vL4pQ0sW3yB7cF1g",
                "call_V2mK8pQ4sX7nR1tY5wZ9bC3d",
            );
            let events = run_cuts(
                responses.format,
                responses.transport,
                limits,
                reused.as_bytes(),
                &[],
                now,
            );
            let failed = failures(&events);
            if failed.len() != 1
                || !matches!(failed[0].kind, ItemFailureKind::IdentifierConflict { .. })
            {
                return Err(format!("reused call_id failures {failed:?}").into());
            }
            let survivors = tool_items(&events);
            if survivors.len() != 1
                || survivors[0].tool_call().map(|c| c.name.as_str()) != Some("shell")
            {
                return Err(format!("reused call_id survivors {survivors:?}").into());
            }
            assert_never_completed_after_failure(&events)?;

            // Deltas for an item whose start was lost fail that item alone.
            let orphaned: String = text
                .split("\n\n")
                .filter(|block| {
                    !(block.contains("response.output_item.added") && block.contains("update_plan"))
                })
                .map(|block| format!("{block}\n\n"))
                .collect();
            let orphaned = orphaned.trim_end_matches('\n').to_owned() + "\n\n";
            let events = run_cuts(
                responses.format,
                responses.transport,
                limits,
                orphaned.as_bytes(),
                &[],
                now,
            );
            let failed = failures(&events);
            if failed.len() != 1
                || !matches!(failed[0].kind, ItemFailureKind::OrphanRepresentation { .. })
            {
                return Err(format!("orphan failures {failed:?}").into());
            }
            assert_expected_tools("orphaned", &events, &RESPONSES_INTERLEAVED_TOOLS[1..])?;
            assert_lossless(&events, orphaned.as_bytes())?;
            writeln!(
                log,
                "responses interleaved, cancellation, max_tokens, Gemini parts, conflicts, orphans: ok"
            )?;
            Ok(())
        },
    );
}

/// Size, nesting, open-item, token, and duration limits produce typed
/// failures without passing a partial item onward.
#[test]
fn test_item_limit_never_corrects_truncated_input() {
    run_logged("test_item_limit_never_corrects_truncated_input", |log| {
        let now = Instant::now();
        let defaults = AssemblyLimits::default();
        let mut rng = SplitMix(0x00A5_7E57_F4A6_0003);

        // Size: the largest tool item of every fixture exceeds a limit one
        // byte below its size; smaller siblings still complete.
        for fixture in FIXTURES {
            let reference = run_whole(fixture, defaults, now);
            let tools = tool_items(&reference);
            let largest = tools.iter().max_by_key(|i| i.buffered_bytes).ok_or("no tools")?;
            // A limit equal to the largest item is not exceeded.
            let exact =
                completed(&reference).iter().map(|i| i.buffered_bytes).max().ok_or("no items")?;
            let at_limit = AssemblyLimits {
                max_item_bytes: exact,
                ..defaults
            };
            if run_cuts(
                fixture.format,
                fixture.transport,
                at_limit,
                &bytes_of(fixture),
                &[],
                now,
            ) != reference
            {
                return Err(
                    format!("{}: an item of exactly the limit failed", fixture.name).into(),
                );
            }
            let limits = AssemblyLimits {
                max_item_bytes: largest.buffered_bytes - 1,
                ..defaults
            };
            let input = bytes_of(fixture);
            let limited = run_cuts(fixture.format, fixture.transport, limits, &input, &[], now);
            let failed = failures(&limited);
            let expected = ItemFailureKind::LimitExceeded(LimitViolation {
                limit: LimitKind::ItemBytes,
                maximum: largest.buffered_bytes - 1,
                observed: 0,
            });
            let hit = failed
                .iter()
                .find(|f| f.item == largest.item_ref)
                .ok_or_else(|| format!("{}: largest item did not fail", fixture.name))?;
            if !matches!(&hit.kind, ItemFailureKind::LimitExceeded(v) if v.limit == LimitKind::ItemBytes && v.observed > v.maximum)
            {
                return Err(
                    format!("{}: {:?} instead of {expected:?}", fixture.name, hit.kind).into(),
                );
            }
            assert_never_completed_after_failure(&limited)?;
            assert_lossless(&limited, &input)?;
            for item in tool_items(&limited) {
                let original =
                    tools.iter().find(|t| t.item_ref == item.item_ref).ok_or("unexpected item")?;
                if item.buffered_bytes > limits.max_item_bytes || **original != *item {
                    return Err(format!(
                        "{}: {} changed under the size limit",
                        fixture.name, item.item_ref
                    )
                    .into());
                }
            }
            for _ in 0..24 {
                let cuts = random_cuts(&mut rng, input.len());
                if run_cuts(
                    fixture.format,
                    fixture.transport,
                    limits,
                    &input,
                    &cuts,
                    now,
                ) != limited
                {
                    return Err(format!(
                        "{}: size failure depends on fragmentation {cuts:?}",
                        fixture.name
                    )
                    .into());
                }
            }
            writeln!(
                log,
                "size: {} fails {} at {} bytes",
                fixture.name, largest.item_ref, largest.buffered_bytes
            )?;
        }

        // Nesting and token count of streamed arguments.
        let deep_args = format!("{}\"x\"{}", "{\"a\":".repeat(40), "}".repeat(40));
        let many_args = format!(
            "{{\"values\":[{}]}}",
            (0..400).map(|n| n.to_string()).collect::<Vec<_>>().join(",")
        );
        for (limit, args, limits) in [
            (
                LimitKind::JsonDepth,
                deep_args.as_str(),
                AssemblyLimits {
                    max_json_depth: 32,
                    ..defaults
                },
            ),
            (
                LimitKind::JsonTokens,
                many_args.as_str(),
                AssemblyLimits {
                    max_json_tokens: 300,
                    ..defaults
                },
            ),
        ] {
            for (format, stream) in [
                (
                    WireFormat::OpenAiChatCompletions,
                    chat_stream_with_args(args),
                ),
                (
                    WireFormat::AnthropicMessages,
                    anthropic_stream_with_args(args),
                ),
            ] {
                let events = run_cuts(format, Transport::Sse, limits, stream.as_bytes(), &[], now);
                let failed = failures(&events);
                let names: Vec<_> = tool_items(&events)
                    .iter()
                    .map(|i| i.tool_call().map(|c| c.name.clone()))
                    .collect();
                let expected_observed = match limit {
                    LimitKind::JsonDepth => 33,
                    _ => 301,
                };
                if failed.len() != 1
                    || failed[0].kind
                        != ItemFailureKind::LimitExceeded(LimitViolation {
                            limit,
                            maximum: if limit == LimitKind::JsonDepth {
                                32
                            } else {
                                300
                            },
                            observed: expected_observed,
                        })
                    || names != [Some("shell".to_owned())]
                {
                    return Err(format!(
                        "{format:?} {limit:?}: failures {failed:?}, completed {names:?}"
                    )
                    .into());
                }
                assert_never_completed_after_failure(&events)?;
                assert_lossless(&events, stream.as_bytes())?;
                for _ in 0..24 {
                    let cuts = random_cuts(&mut rng, stream.len());
                    if run_cuts(
                        format,
                        Transport::Sse,
                        limits,
                        stream.as_bytes(),
                        &cuts,
                        now,
                    ) != events
                    {
                        return Err(format!("{format:?} {limit:?} depends on fragmentation").into());
                    }
                }
            }
            // A non-streaming body over the limit is never parsed: typed
            // stream failure, no item.
            let body = anthropic_body_with_args(args);
            let events = run_cuts(
                WireFormat::AnthropicMessages,
                Transport::Json,
                limits,
                body.as_bytes(),
                &[],
                now,
            );
            let stream_failed = events.iter().any(|e| matches!(e, AssemblyEvent::StreamFailed(f) if matches!(f.kind, StreamFailureKind::LimitExceeded(v) if v.limit == limit)));
            if !stream_failed || !completed(&events).is_empty() {
                return Err(format!("JSON body {limit:?}: {events:?}").into());
            }
            writeln!(
                log,
                "{limit:?}: streamed arguments fail typed, JSON body fails typed"
            )?;
        }

        // Open items: with one open tool call allowed, the second of two
        // simultaneously open calls fails (OpenAI Chat completes every call
        // of a choice only at its finish_reason); sequential Anthropic blocks
        // both complete because each is resolved before the next opens.
        let one = AssemblyLimits {
            max_open_items: 1,
            ..defaults
        };
        let tools_only = ItemSelection::TOOL_CALLS;
        for name in [
            "openai_chat_interleaved.sse",
            "openai_responses_interleaved.sse",
            "openai_chat_tools.sse",
        ] {
            let fixture = fixture_named(name);
            let events = run_selected(
                fixture.format,
                fixture.transport,
                one,
                tools_only,
                &bytes_of(fixture),
                &[],
                now,
            );
            let failed = failures(&events);
            let open_limit = ItemFailureKind::LimitExceeded(LimitViolation {
                limit: LimitKind::OpenItems,
                maximum: 1,
                observed: 2,
            });
            if failed.iter().filter(|f| f.kind == open_limit).count() != 1
                || tool_items(&events).len() != 1
            {
                return Err(format!("{name} open-item limit: {failed:?}").into());
            }
            assert_never_completed_after_failure(&events)?;
        }
        let anthropic = fixture_named("anthropic_messages_tools.sse");
        for selection in [tools_only, ItemSelection::ALL] {
            let events = run_selected(
                anthropic.format,
                anthropic.transport,
                one,
                selection,
                &bytes_of(anthropic),
                &[],
                now,
            );
            if !failures(&events).is_empty() || tool_items(&events).len() != 2 {
                return Err(format!(
                    "sequential Anthropic blocks under one open item: {:?}",
                    failures(&events)
                )
                .into());
            }
        }
        // With text selected too, the Chat text item is open until the
        // finish_reason, so it occupies the only slot and both calls fail.
        let chat = fixture_named("openai_chat_tools.sse");
        let events = run_cuts(chat.format, chat.transport, one, &bytes_of(chat), &[], now);
        if failures(&events).len() != 2
            || !tool_items(&events).is_empty()
            || completed(&events).len() != 1
        {
            return Err(format!(
                "Chat text plus calls under one open item: {:?}",
                failures(&events)
            )
            .into());
        }
        writeln!(
            log,
            "open items: simultaneous calls limited, sequential blocks unaffected"
        )?;

        // Duration: an item open across a stall longer than the limit fails,
        // whether the stall ends with bytes or with a poll; items opened after
        // the stall complete.
        let fixture = fixture_named("openai_responses_tools.sse");
        let input = bytes_of(fixture);
        let reference = run_whole(fixture, defaults, now);
        let shell = tool_items(&reference)[0].clone();
        let stall_at =
            frames(&reference)[shell.representations[2].frame.0 as usize].span.end as usize;
        let limits = AssemblyLimits {
            max_buffering: Duration::from_secs(120),
            ..defaults
        };
        let later = now + Duration::from_secs(121);
        for poll in [false, true] {
            let mut assembler = assembler(fixture.format, fixture.transport, limits);
            let mut events = assembler.push(&input[..stall_at], now);
            if poll {
                // The stall alone, with no new bytes, fails the item.
                let polled = assembler.poll(later);
                if failures(&polled).len() != 1 {
                    return Err(format!("poll after the stall: {polled:?}").into());
                }
                events.extend(polled);
            }
            events.extend(assembler.push(&input[stall_at..], later));
            events.extend(assembler.finish(later));
            let failed = failures(&events);
            let expected = ItemFailureKind::LimitExceeded(LimitViolation {
                limit: LimitKind::BufferingDuration,
                maximum: 120_000,
                observed: 121_000,
            });
            if failed.len() != 1 || failed[0].item != shell.item_ref || failed[0].kind != expected {
                return Err(format!("duration (poll={poll}): {failed:?}").into());
            }
            let names: Vec<_> = tool_items(&events)
                .iter()
                .filter_map(|i| i.tool_call().map(|c| c.name.clone()))
                .collect();
            if names != ["update_plan", "apply_patch"] {
                return Err(format!("duration (poll={poll}) survivors {names:?}").into());
            }
            assert_never_completed_after_failure(&events)?;
            assert_lossless(&events, &input)?;
        }
        let json = fixture_named("openai_responses_tools.json");
        let json_input = bytes_of(json);
        // A JSON body buffered exactly the limit still assembles.
        let json_reference = run_whole(json, defaults, now);
        let mut exact_assembler = assembler(json.format, json.transport, limits);
        let mut events = exact_assembler.push(&json_input[..100], now);
        events.extend(exact_assembler.push(&json_input[100..], now + Duration::from_secs(120)));
        events.extend(exact_assembler.finish(now + Duration::from_secs(120)));
        if events != json_reference {
            return Err("a JSON body buffered exactly the limit failed".into());
        }
        let mut late_assembler = assembler(json.format, json.transport, limits);
        let mut events = late_assembler.push(&json_input[..100], now);
        // Polling after the stall fails the buffered body without new bytes.
        let polled = late_assembler.poll(later);
        if !polled.iter().any(|e| matches!(e, AssemblyEvent::StreamFailed(_))) {
            return Err(format!("JSON poll after the stall: {polled:?}").into());
        }
        events.extend(polled);
        events.extend(late_assembler.push(&json_input[100..], later));
        events.extend(late_assembler.finish(later));
        if !events.iter().any(|e| matches!(e, AssemblyEvent::StreamFailed(f) if matches!(f.kind, StreamFailureKind::LimitExceeded(v) if v.limit == LimitKind::BufferingDuration)))
            || !completed(&events).is_empty()
        {
            return Err(format!("JSON duration: {events:?}").into());
        }
        assert_lossless(&events, &json_input)?;
        writeln!(
            log,
            "duration: stalled SSE item and stalled JSON body fail typed"
        )?;

        // Frame size: a frame over the limit fails the stream into raw
        // pass-through at a fragmentation-independent offset; a frame of
        // exactly the limit, or a JSON body of exactly the limit, does not.
        let largest_frame =
            frames(&reference).iter().map(|f| f.raw.len()).max().ok_or("no frames")?;
        let exact = AssemblyLimits {
            max_frame_bytes: largest_frame as u64,
            ..defaults
        };
        for _ in 0..8 {
            let cuts = random_cuts(&mut rng, input.len());
            if run_cuts(fixture.format, fixture.transport, exact, &input, &cuts, now) != reference {
                return Err(format!("a frame of exactly the limit failed under {cuts:?}").into());
            }
        }
        let body_exact = AssemblyLimits {
            max_frame_bytes: json_input.len() as u64,
            ..defaults
        };
        if run_whole(json, body_exact, now) != json_reference {
            return Err("a JSON body of exactly the limit failed".into());
        }
        let body_over = AssemblyLimits {
            max_frame_bytes: json_input.len() as u64 - 1,
            ..defaults
        };
        let over = run_whole(json, body_over, now);
        assert_lossless(&over, &json_input)?;
        if !completed(&over).is_empty()
            || !over.iter().any(|e| {
                matches!(e, AssemblyEvent::StreamFailed(f)
                if f.offset == json_input.len() as u64 - 1
                    && f.kind == StreamFailureKind::LimitExceeded(LimitViolation {
                        limit: LimitKind::FrameBytes,
                        maximum: json_input.len() as u64 - 1,
                        observed: json_input.len() as u64,
                    }))
            })
        {
            return Err(format!("JSON body over the frame limit: {over:?}").into());
        }
        let limits = AssemblyLimits {
            max_frame_bytes: largest_frame as u64 - 1,
            ..defaults
        };
        let limited = run_cuts(fixture.format, fixture.transport, limits, &input, &[], now);
        assert_lossless(&limited, &input)?;
        assert_never_completed_after_failure(&limited)?;
        let offsets: Vec<_> = limited
            .iter()
            .filter_map(|e| match e {
                AssemblyEvent::StreamFailed(f) => Some(f.offset),
                _ => None,
            })
            .collect();
        if offsets.len() != 1 || !frames(&limited).iter().any(|f| f.kind == FrameKind::Bypass) {
            return Err(format!("frame limit: {offsets:?}").into());
        }
        for _ in 0..24 {
            let cuts = random_cuts(&mut rng, input.len());
            let events = run_cuts(
                fixture.format,
                fixture.transport,
                limits,
                &input,
                &cuts,
                now,
            );
            assert_lossless(&events, &input)?;
            let again: Vec<_> = events
                .iter()
                .filter_map(|e| match e {
                    AssemblyEvent::StreamFailed(f) => Some(f.offset),
                    _ => None,
                })
                .collect();
            if again != offsets
                || completed(&events) != completed(&limited)
                || failures(&events) != failures(&limited)
            {
                return Err(format!("frame limit depends on fragmentation {cuts:?}").into());
            }
        }
        writeln!(log, "frame size: stream failure at offset {offsets:?}")?;

        // Truncation anywhere: for every prefix, each item completed from the
        // prefix is identical to the item from the whole response, and every
        // item open at the cut fails as truncated.
        let mut prefixes = 0;
        for fixture in FIXTURES.iter().filter(|f| f.transport == Transport::Sse) {
            let input = bytes_of(fixture);
            let whole = completed(&run_whole(fixture, defaults, now));
            let step = (input.len() / 400).max(1);
            for cut in (0..input.len()).step_by(step).chain(
                frames(&run_whole(fixture, defaults, now)).iter().map(|f| f.span.end as usize),
            ) {
                let events = run_cuts(
                    fixture.format,
                    fixture.transport,
                    defaults,
                    &input[..cut],
                    &[],
                    now,
                );
                assert_never_completed_after_failure(&events)?;
                for item in completed(&events) {
                    // `buffered_bytes` may legitimately differ by the final
                    // CR of a CRLF pair that the cut separated from its LF.
                    let same = |w: &Arc<LogicalItem>| {
                        w.item_ref == item.item_ref
                            && w.identity == item.identity
                            && w.body == item.body
                            && w.representations == item.representations
                    };
                    if !whole.iter().any(same) {
                        return Err(format!(
                            "{} cut at {cut}: partial {} handed onward",
                            fixture.name, item.item_ref
                        )
                        .into());
                    }
                }
                let open_items = failures(&events);
                if open_items.iter().any(|f| !matches!(f.kind, ItemFailureKind::Truncated { .. })) {
                    return Err(format!("{} cut at {cut}: {open_items:?}", fixture.name).into());
                }
                // Every item the prefix buffered is resolved: completed, or
                // failed as truncated. None is left silently pending.
                let buffered: BTreeSet<ItemRef> =
                    frames(&events).iter().flat_map(|f| f.carries.iter().map(|c| c.item)).collect();
                let resolved: BTreeSet<ItemRef> = completed(&events)
                    .iter()
                    .map(|i| i.item_ref)
                    .chain(open_items.iter().map(|f| f.item))
                    .collect();
                if buffered != resolved {
                    return Err(format!(
                        "{} cut at {cut}: buffered {buffered:?}, resolved {resolved:?}",
                        fixture.name
                    )
                    .into());
                }
                let whole_tools = whole.iter().filter(|i| i.tool_call().is_some()).count();
                let seen = completed(&events).iter().filter(|i| i.tool_call().is_some()).count()
                    + open_items
                        .iter()
                        .filter(|f| {
                            whole.iter().any(|w| w.item_ref == f.item && w.tool_call().is_some())
                        })
                        .count();
                if seen > whole_tools {
                    return Err(format!(
                        "{} cut at {cut}: more tool items than the response",
                        fixture.name
                    )
                    .into());
                }
                prefixes += 1;
            }
        }
        // Provider-reported truncation of a whole choice.
        let chat = String::from_utf8(bytes_of(fixture_named("openai_chat_tools.sse")))?;
        let cut_off = chat.replace(
            "\"finish_reason\":\"tool_calls\"",
            "\"finish_reason\":\"length\"",
        );
        let events = run_cuts(
            WireFormat::OpenAiChatCompletions,
            Transport::Sse,
            defaults,
            cut_off.as_bytes(),
            &[],
            now,
        );
        let failed = failures(&events);
        if !tool_items(&events).is_empty()
            || failed.len() != 3
            || failed.iter().any(|f| !matches!(f.kind, ItemFailureKind::Truncated { .. }))
        {
            return Err(format!("finish_reason length: {failed:?}").into());
        }
        let lifecycle_seen = events.iter().any(|e| matches!(e, AssemblyEvent::Lifecycle(l) if l.kind == LifecycleKind::FinishReason && l.detail.as_deref() == Some("length")));
        if !lifecycle_seen {
            return Err("finish_reason length lifecycle missing".into());
        }
        writeln!(
            log,
            "truncation: {prefixes} prefixes, no partial item handed onward"
        )?;
        Ok(())
    });
}

/// Frames before and between buffered items stream immediately; a frame is
/// held only while an item it carries is unresolved.
#[test]
fn release_gate_streams_unrelated_frames_while_items_are_buffered() {
    run_logged(
        "release_gate_streams_unrelated_frames_while_items_are_buffered",
        |log| {
            let now = Instant::now();
            let fixture = fixture_named("anthropic_messages_tools.sse");
            let input = bytes_of(fixture);
            let mut assembler = ItemAssembler::new(
                fixture.format,
                fixture.transport,
                AssemblyLimits::default(),
                ItemSelection::TOOL_CALLS,
            );
            let mut gate = ReleaseGate::new();
            let mut released: Vec<FrameRecord> = Vec::new();
            let mut held_peak = 0;
            let mut first_tool_frame = None;
            let mut events = Vec::new();
            for chunk in input.chunks(97) {
                events.extend(assembler.push(chunk, now));
            }
            events.extend(assembler.finish(now));
            for event in &events {
                match event {
                    AssemblyEvent::Frame(frame) => {
                        if first_tool_frame.is_none() && !frame.carries.is_empty() {
                            first_tool_frame = Some(frame.id);
                            // Thinking, ping, and text streamed before any tool.
                            if released.len() as u64 != frame.id.0 || gate.held_frames() != 0 {
                                return Err("frames before the first tool were held".into());
                            }
                        }
                        released.extend(gate.admit(frame.clone()));
                        held_peak = held_peak.max(gate.held_frames());
                    }
                    AssemblyEvent::ItemCompleted(item) => {
                        released.extend(gate.resolve(item.item_ref))
                    }
                    AssemblyEvent::ItemFailed(failure) => {
                        released.extend(gate.resolve(failure.item))
                    }
                    _ => {}
                }
            }
            if gate.held_frames() != 0 || held_peak == 0 {
                return Err(format!("held {} at end, peak {held_peak}", gate.held_frames()).into());
            }
            let rebuilt: Vec<u8> = released.iter().flat_map(|f| f.raw.iter().copied()).collect();
            if rebuilt != input {
                return Err("released frames do not rebuild the stream in order".into());
            }
            let text_frames = frames(&events).iter().filter(|f| f.carries.is_empty()).count();
            writeln!(
                log,
                "peak held frames {held_peak}, {text_frames} frames carried no eligible item"
            )?;

            // Gemini text completes as soon as the model moves on to function
            // calls, not at the end of the response.
            let gemini = fixture_named("gemini_generate_content_tools.sse");
            let events = run_whole(gemini, AssemblyLimits::default(), now);
            let order: Vec<_> = completed(&events).iter().map(|i| i.text().is_some()).collect();
            let text = completed(&events)
                .into_iter()
                .find(|i| i.text().is_some())
                .ok_or("no Gemini text")?;
            let call = tool_items(&events).first().cloned().ok_or("no Gemini call")?;
            let text_end = text.representations.last().ok_or("no representation")?.frame;
            if order != [true, false, false] || text_end != call.representations[0].frame {
                return Err(format!("Gemini text completion order {order:?} at {text_end}").into());
            }
            Ok(())
        },
    );
}

/// Every OpenAI and Anthropic fixture event deserializes through the provider
/// SDK types (not their catch-all variants), and Gemini fixtures carry the
/// documented `GenerateContentResponse` fields.
#[test]
fn fixtures_deserialize_through_provider_sdk_types() {
    run_logged("fixtures_deserialize_through_provider_sdk_types", |log| {
        use anthropic_ai_sdk::types::message::{CreateMessageResponse, StreamEvent};
        use async_openai::types::responses::{Response, ResponseEvent};
        use async_openai::types::{
            CreateChatCompletionResponse, CreateChatCompletionStreamResponse,
        };

        let mut checked = 0;
        for fixture in FIXTURES {
            let input = bytes_of(fixture);
            let payloads: Vec<String> = match fixture.transport {
                Transport::Json => vec![String::from_utf8(input)?],
                Transport::Sse => sse_payloads(&input)?,
                Transport::WebSocket => return Err("no WebSocket fixture file".into()),
            };
            for payload in payloads.iter().filter(|p| p.as_str() != "[DONE]") {
                match (fixture.format, fixture.transport) {
                    (WireFormat::OpenAiChatCompletions, Transport::Sse | Transport::WebSocket) => {
                        serde_json::from_str::<CreateChatCompletionStreamResponse>(payload)?;
                    }
                    (WireFormat::OpenAiChatCompletions, Transport::Json) => {
                        serde_json::from_str::<CreateChatCompletionResponse>(payload)?;
                    }
                    (WireFormat::OpenAiResponses, Transport::Sse | Transport::WebSocket) => {
                        let (payload, custom_items) = split_custom_tool_calls(payload)?;
                        let event: ResponseEvent = serde_json::from_str(&payload)?;
                        // async-openai 0.29 predates the custom-tool input events.
                        let custom = payload.contains("\"response.custom_tool_call_input.");
                        if matches!(event, ResponseEvent::Unknown(_)) != custom {
                            return Err(
                                format!("{}: SDK did not model {payload}", fixture.name).into()
                            );
                        }
                        checked += custom_items;
                    }
                    (WireFormat::OpenAiResponses, Transport::Json) => {
                        let (payload, custom_items) = split_custom_tool_calls(payload)?;
                        serde_json::from_str::<Response>(&payload)?;
                        checked += custom_items;
                    }
                    (WireFormat::AnthropicMessages, Transport::Sse | Transport::WebSocket) => {
                        serde_json::from_str::<StreamEvent>(payload)?;
                    }
                    (WireFormat::AnthropicMessages, Transport::Json) => {
                        serde_json::from_str::<CreateMessageResponse>(payload)?;
                    }
                    (WireFormat::GeminiGenerateContent, _) => {
                        let value: serde_json::Value = serde_json::from_str(payload)?;
                        if value.pointer("/candidates/0/content/role")
                            != Some(&serde_json::json!("model"))
                            || value.get("responseId").is_none()
                            || value.get("usageMetadata").is_none()
                        {
                            return Err(
                                format!("{}: not a GenerateContentResponse", fixture.name).into()
                            );
                        }
                    }
                }
                checked += 1;
            }
        }
        for payload in sse_payloads(ANTHROPIC_MAX_TOKENS)? {
            serde_json::from_str::<StreamEvent>(&payload)?;
            checked += 1;
        }
        writeln!(
            log,
            "{checked} payloads deserialized through provider types"
        )?;
        Ok(())
    });
}

#[test]
fn inference_paths_and_content_types_select_the_assembler() {
    run_logged(
        "inference_paths_and_content_types_select_the_assembler",
        |log| {
            assert_inference_classification();
            writeln!(log, "inference path and content-type classification: ok")?;
            Ok(())
        },
    );
}

fn assert_inference_classification() {
    assert_eq!(
        WireFormat::from_inference_path("/v1/messages"),
        Some(WireFormat::AnthropicMessages)
    );
    assert_eq!(
        WireFormat::from_inference_path("/v1/chat/completions"),
        Some(WireFormat::OpenAiChatCompletions)
    );
    assert_eq!(
        WireFormat::from_inference_path("/compatible-mode/v1/chat/completions"),
        Some(WireFormat::OpenAiChatCompletions)
    );
    assert_eq!(
        WireFormat::from_inference_path("/v1/responses"),
        Some(WireFormat::OpenAiResponses)
    );
    assert_eq!(
        WireFormat::from_inference_path("/backend-api/codex/responses"),
        Some(WireFormat::OpenAiResponses)
    );
    assert_eq!(
        WireFormat::from_inference_path("/v1/responses/resp_1/events"),
        Some(WireFormat::OpenAiResponses)
    );
    assert_eq!(
        WireFormat::from_inference_path(
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        ),
        Some(WireFormat::GeminiGenerateContent)
    );
    assert_eq!(
        WireFormat::from_inference_path("/v1internal:streamGenerateContent"),
        Some(WireFormat::GeminiGenerateContent)
    );
    assert_eq!(WireFormat::from_inference_path("/v1/completions"), None);
    assert_eq!(WireFormat::from_inference_path("/v1/models"), None);
    assert_eq!(
        WireFormat::from_inference_path("/v1/fine_tuning/jobs/ft_1/events"),
        None
    );
    assert_eq!(
        WireFormat::from_inference_path("/v1/responses/resp_1/cancel"),
        None
    );
    assert_eq!(
        Transport::from_content_type("text/event-stream; charset=utf-8"),
        Transport::Sse
    );
    assert_eq!(
        Transport::from_content_type("application/json"),
        Transport::Json
    );
}

#[test]
fn unknown_events_are_preserved_and_fail_only_items_they_reference() {
    run_logged(
        "unknown_events_are_preserved_and_fail_only_items_they_reference",
        |_log| {
            let now = Instant::now();
            let fixture = fixture_named("openai_responses_interleaved.sse");
            let text = String::from_utf8(bytes_of(fixture))?;
            let marker = "event: response.function_call_arguments.done";
            let at = text.find(marker).ok_or("no done event")?;
            let unknown = "event: response.future_annotation\ndata: {\"type\":\"response.future_annotation\",\"sequence_number\":999,\"note\":\"unmodelled\"}\n\n: keep-alive\n\nevent: response.function_call_arguments.redacted\ndata: {\"type\":\"response.function_call_arguments.redacted\",\"item_id\":\"fc_68dd3a20a6f48191c3d4e5f6a7b8c9d00c9d2e4f6a8b0c1d\",\"output_index\":0}\n\n";
            let stream = format!("{}{unknown}{}", &text[..at], &text[at..]);
            let events = run_cuts(
                fixture.format,
                fixture.transport,
                AssemblyLimits::default(),
                stream.as_bytes(),
                &[],
                now,
            );
            assert_lossless(&events, stream.as_bytes())?;
            let unknown_frames = frames(&events)
                .iter()
                .filter(|f| matches!(f.kind, FrameKind::UnknownEvent { .. }))
                .count();
            let comments = frames(&events).iter().filter(|f| f.kind == FrameKind::Comment).count();
            if unknown_frames != 2 || comments != 1 {
                return Err(format!("unknown frames {unknown_frames}, comments {comments}").into());
            }
            let failed = failures(&events);
            if failed.len() != 1
                || failed[0].identity.call_id.as_deref() != Some("call_V2mK8pQ4sX7nR1tY5wZ9bC3d")
                || !matches!(&failed[0].kind, ItemFailureKind::UnknownRepresentation { event_type } if event_type.ends_with(".redacted"))
            {
                return Err(format!("unknown-event failures {failed:?}").into());
            }
            assert_expected_tools("unknown", &events, &RESPONSES_INTERLEAVED_TOOLS[..1])?;
            Ok(())
        },
    );
}

/// Every repeated representation of an item must agree with the assembled
/// content, and the provider's own status of an item is authoritative.
#[test]
fn repeated_representations_must_agree_and_provider_status_is_honored() {
    run_logged(
        "repeated_representations_must_agree_and_provider_status_is_honored",
        |log| {
            let now = Instant::now();
            let limits = AssemblyLimits::default();
            let fixture = fixture_named("openai_responses_tools.sse");
            let text = String::from_utf8(bytes_of(fixture))?;
            let blocks: Vec<&str> = text.split_inclusive("\n\n").collect();
            let rewrite =
                |predicate: &dyn Fn(&str) -> bool, edit: &dyn Fn(&str) -> String| -> String {
                    blocks
                        .iter()
                        .map(|b| {
                            if predicate(b) {
                                edit(b)
                            } else {
                                (*b).to_owned()
                            }
                        })
                        .collect()
                };
            let shell_id = "fc_68dd3a20a6f48191c3d4e5f6a7b8c9d00c9d2e4f6a8b0c1d";
            let timeout = r#"timeout_ms\":120000"#;
            let changed_timeout = r#"timeout_ms\":999"#;

            // `function_call_arguments.done` disagreeing with the deltas.
            let stream = rewrite(
                &|b| {
                    b.starts_with("event: response.function_call_arguments.done")
                        && b.contains(shell_id)
                },
                &|b| b.replace(timeout, changed_timeout),
            );
            if stream == text {
                return Err("arguments.done rewrite did not apply".into());
            }
            let events = run_cuts(
                fixture.format,
                fixture.transport,
                limits,
                stream.as_bytes(),
                &[],
                now,
            );
            let failed = failures(&events);
            if failed.len() != 1
                || failed[0].identity.item_id.as_deref() != Some(shell_id)
                || !matches!(
                    failed[0].kind,
                    ItemFailureKind::InconsistentRepresentation { .. }
                )
            {
                return Err(format!("inconsistent arguments.done: {failed:?}").into());
            }
            assert_never_completed_after_failure(&events)?;

            // The `response.completed` echo disagreeing with a completed item is
            // reported against that item without mutating it.
            let stream = rewrite(&|b| b.starts_with("event: response.completed"), &|b| {
                b.replace(timeout, changed_timeout)
            });
            if stream == text {
                return Err("response.completed rewrite did not apply".into());
            }
            let events = run_cuts(
                fixture.format,
                fixture.transport,
                limits,
                stream.as_bytes(),
                &[],
                now,
            );
            let conflicts: Vec<_> = events
                .iter()
                .filter_map(|e| match e {
                    AssemblyEvent::RepresentationConflict { item, .. } => Some(*item),
                    _ => None,
                })
                .collect();
            let shell = tool_items(&events)
                .into_iter()
                .find(|i| i.identity.item_id.as_deref() == Some(shell_id))
                .ok_or("shell")?;
            if conflicts != [shell.item_ref] || !failures(&events).is_empty() {
                return Err(format!("echo conflict: {conflicts:?}").into());
            }
            let timeout_value = shell
                .tool_call()
                .and_then(|c| match &c.input {
                    ToolInput::Json(arguments) => arguments.value().cloned(),
                    ToolInput::Freeform { .. } => None,
                })
                .and_then(|v| v.get("timeout_ms").cloned());
            if timeout_value != Some(serde_json::json!(120000)) {
                return Err("the echo changed the completed item".into());
            }

            // An echo that restates a different call_id is a conflict too.
            let shell_call = "call_V2mK8pQ4sX7nR1tY5wZ9bC3d";
            let stream = rewrite(&|b| b.starts_with("event: response.completed"), &|b| {
                b.replace(shell_call, "call_RENAMEDxxxxxxxxxxxxxxxxx")
            });
            let events = run_cuts(
                fixture.format,
                fixture.transport,
                limits,
                stream.as_bytes(),
                &[],
                now,
            );
            let conflicts = events
                .iter()
                .filter(|e| {
                    matches!(e, AssemblyEvent::RepresentationConflict { item, detail, .. }
                    if *item == shell.item_ref && detail.contains("CallId"))
                })
                .count();
            if conflicts != 1 || !failures(&events).is_empty() {
                return Err(format!("renamed call_id echo: {conflicts} conflicts").into());
            }

            // An item the provider marks incomplete is truncated, never complete.
            let stream = rewrite(
                &|b| b.starts_with("event: response.output_item.done") && b.contains(shell_id),
                &|b| b.replace(r#""status":"completed""#, r#""status":"incomplete""#),
            );
            if stream == text {
                return Err("output_item.done rewrite did not apply".into());
            }
            let events = run_cuts(
                fixture.format,
                fixture.transport,
                limits,
                stream.as_bytes(),
                &[],
                now,
            );
            let failed = failures(&events);
            if failed.len() != 1
                || failed[0].identity.item_id.as_deref() != Some(shell_id)
                || !matches!(&failed[0].kind, ItemFailureKind::Truncated { detail } if detail.contains("incomplete"))
            {
                return Err(format!("incomplete item status: {failed:?}").into());
            }
            assert_never_completed_after_failure(&events)?;

            // A response that ends `response.incomplete` while a call is still
            // streaming truncates that call.
            let shell_start = text.find(&format!(r#""id":"{shell_id}""#)).ok_or("no shell")?;
            let resume = text[shell_start..]
                .find("event: response.function_call_arguments.done")
                .ok_or("no done")?
                + shell_start;
            let incomplete = concat!(
                "event: response.incomplete\n",
                r#"data: {"type":"response.incomplete","sequence_number":90,"response":{"id":"resp_68dd3a1f5e0c8191b7a2c4d6e8f0a1b30c9d2e4f6a8b0c1d","object":"response","created_at":1759305600,"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[]}}"#,
                "\n\n"
            );
            let stream = format!("{}{incomplete}", &text[..resume]);
            let events = run_cuts(
                fixture.format,
                fixture.transport,
                limits,
                stream.as_bytes(),
                &[],
                now,
            );
            let failed = failures(&events);
            if failed.len() != 1
                || failed[0].identity.item_id.as_deref() != Some(shell_id)
                || !matches!(&failed[0].kind, ItemFailureKind::Truncated { detail } if detail.contains("max_output_tokens"))
            {
                return Err(format!("response.incomplete: {failed:?}").into());
            }
            writeln!(
                log,
                "arguments.done mismatch, echo conflict, incomplete status, response.incomplete: typed"
            )?;
            Ok(())
        },
    );
}

/// Edge representations either assemble exactly or fail closed with a typed
/// reason; none is handed onward incomplete.
#[test]
fn edge_representations_assemble_exactly_or_fail_closed() {
    run_logged(
        "edge_representations_assemble_exactly_or_fail_closed",
        |log| {
            let now = Instant::now();
            let limits = AssemblyLimits::default();
            let sse = |format: WireFormat, stream: &str| {
                run_cuts(format, Transport::Sse, limits, stream.as_bytes(), &[], now)
            };
            let only_failure =
                |events: &[AssemblyEvent]| -> Result<ItemFailureKind, Box<dyn Error>> {
                    let failed = failures(events);
                    assert_never_completed_after_failure(events)?;
                    match failed.as_slice() {
                        [one] => Ok(one.kind.clone()),
                        other => Err(format!("expected one failure, got {other:?}").into()),
                    }
                };
            let json_value = |item: &Arc<LogicalItem>| match item.tool_call().map(|c| &c.input) {
                Some(ToolInput::Json(arguments)) => {
                    (arguments.text().to_owned(), arguments.value().cloned())
                }
                _ => (String::new(), None),
            };

            // Anthropic tool_use without input fragments keeps the start input.
            let anthropic = concat!(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_e\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-4-5-20250929\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":4,\"output_tokens\":1}}}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_e\",\"name\":\"TodoRead\",\"input\":{}}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\"}}\n\n",
                "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":9}}\n\n",
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            );
            let events = sse(WireFormat::AnthropicMessages, anthropic);
            let items = tool_items(&events);
            if items.len() != 1
                || json_value(&items[0]) != ("{}".to_owned(), Some(serde_json::json!({})))
            {
                return Err(format!("argument-less tool_use: {items:?}").into());
            }

            // A provider-executed server_tool_use block streams its own
            // input_json_delta fragments; they are opaque, not orphaned tool calls.
            let server_tool = anthropic.replace(
            "{\"type\":\"tool_use\",\"id\":\"toolu_e\",\"name\":\"TodoRead\",\"input\":{}}",
            "{\"type\":\"server_tool_use\",\"id\":\"srvtoolu_e\",\"name\":\"web_search\",\"input\":{}}",
        )
        .replace(
            "\"partial_json\":\"\"",
            "\"partial_json\":\"{\\\"query\\\": \\\"rust sse\\\"}\"",
        );
            let events = sse(WireFormat::AnthropicMessages, &server_tool);
            if !failures(&events).is_empty()
                || !completed(&events).is_empty()
                || frames(&events).iter().any(|f| !f.carries.is_empty())
                || !server_tool.contains("srvtoolu_e")
                || !server_tool.contains("rust sse")
            {
                return Err(format!("server_tool_use: {:?}", failures(&events)).into());
            }

            // A thinking delta on a tool block, or a delta of an unknown type,
            // is an unknown representation of that item.
            let mixed = anthropic.replace(
                "{\"type\":\"input_json_delta\",\"partial_json\":\"\"}",
                "{\"type\":\"citations_delta\",\"citation\":{}}",
            );
            let kind = only_failure(&sse(WireFormat::AnthropicMessages, &mixed))?;
            if !matches!(&kind, ItemFailureKind::UnknownRepresentation { event_type } if event_type.contains("citations_delta"))
            {
                return Err(format!("unknown Anthropic delta: {kind:?}").into());
            }

            // An Anthropic error event mid-block terminates the open call.
            let errored = anthropic.replace(
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n",
        );
            let kind = only_failure(&sse(WireFormat::AnthropicMessages, &errored))?;
            if kind
                != (ItemFailureKind::ProviderTerminated {
                    reason: "overloaded_error".to_owned(),
                })
            {
                return Err(format!("Anthropic error event: {kind:?}").into());
            }

            // Gemini: a call without args has empty arguments; streamed
            // partialArgs are not assembled.
            let gemini = |call: &str| {
                format!(
                    "data: {{\"candidates\": [{{\"content\": {{\"parts\": [{{\"functionCall\": {call}}}],\"role\": \"model\"}},\"finishReason\": \"STOP\",\"index\": 0}}],\"modelVersion\": \"gemini-2.5-pro\",\"responseId\": \"r1\"}}\r\n\r\n"
                )
            };
            let events = sse(
                WireFormat::GeminiGenerateContent,
                &gemini(r#"{"name": "list_directory"}"#),
            );
            let items = tool_items(&events);
            if items.len() != 1
                || json_value(&items[0]) != ("{}".to_owned(), Some(serde_json::json!({})))
            {
                return Err(format!("argument-less functionCall: {items:?}").into());
            }
            let partial = gemini(
                r#"{"name": "write_file", "partialArgs": [{"jsonPath": "$.content", "stringValue": "pub fn"}], "willContinue": true}"#,
            );
            let kind = only_failure(&sse(WireFormat::GeminiGenerateContent, &partial))?;
            if !matches!(kind, ItemFailureKind::UnsupportedRepresentation { .. }) {
                return Err(format!("Gemini partialArgs: {kind:?}").into());
            }
            // Either streaming marker alone is enough to refuse the call.
            for call in [
                r#"{"name": "write_file", "args": {"file_path": "a"}, "willContinue": true}"#,
                r#"{"name": "write_file", "partialArgs": [{"jsonPath": "$.file_path", "stringValue": "a"}]}"#,
                r#"{"args": {"file_path": "a"}}"#,
            ] {
                let kind = only_failure(&sse(WireFormat::GeminiGenerateContent, &gemini(call)))?;
                if !matches!(kind, ItemFailureKind::UnsupportedRepresentation { .. }) {
                    return Err(format!("Gemini {call}: {kind:?}").into());
                }
            }
            // A stray non-object `response` field is not the Code Assist
            // envelope.
            let stray = gemini(r#"{"name": "list_directory", "args": {"path": "."}}"#)
                .replace("\"responseId\"", "\"response\": \"ignored\",\"responseId\"");
            if !stray.contains("\"response\": \"ignored\"")
                || tool_items(&sse(WireFormat::GeminiGenerateContent, &stray)).len() != 1
            {
                return Err("a stray response field hid the candidates".into());
            }

            // Anthropic: a tool_use without an id is refused; a text block
            // whose start already carries text keeps it.
            let no_id = anthropic.replace("\"id\":\"toolu_e\",", "");
            let kind = only_failure(&sse(WireFormat::AnthropicMessages, &no_id))?;
            if !matches!(kind, ItemFailureKind::UnsupportedRepresentation { .. }) {
                return Err(format!("tool_use without id: {kind:?}").into());
            }
            let text_start = concat!(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-4-5-20250929\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":4,\"output_tokens\":1}}}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"Hello\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\", world\"}}\n\n",
                "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":3}}\n\n",
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            );
            let texts: Vec<_> = completed(&sse(WireFormat::AnthropicMessages, text_start))
                .iter()
                .filter_map(|i| i.text().map(|t| t.text.clone()))
                .collect();
            if texts != ["Hello, world"] {
                return Err(format!("Anthropic start text: {texts:?}").into());
            }

            // Anthropic non-streaming max_tokens: only the last block is cut.
            let json = fixture_named("anthropic_messages_tools.json");
            let body = String::from_utf8(bytes_of(json))?.replace(
                "\"stop_reason\":\"tool_use\"",
                "\"stop_reason\":\"max_tokens\"",
            );
            let events = run_cuts(
                json.format,
                json.transport,
                limits,
                body.as_bytes(),
                &[],
                now,
            );
            let kind = only_failure(&events)?;
            let survivors: Vec<_> = tool_items(&events)
                .iter()
                .filter_map(|i| i.tool_call().map(|c| c.name.clone()))
                .collect();
            if !matches!(&kind, ItemFailureKind::Truncated { detail } if detail.contains("max_tokens"))
                || survivors != ["Bash"]
                || completed(&events).iter().filter(|i| i.text().is_some()).count() != 1
            {
                return Err(format!("JSON max_tokens: {kind:?}, {survivors:?}").into());
            }

            // OpenAI Chat: a deprecated function_call, a tool delta without an
            // index, a later delta renaming its call, and a delta for a call
            // whose opening delta was never seen.
            let chunk = |delta: &str, finish: &str| {
                format!(
                    "data: {{\"id\":\"chatcmpl-e\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{{\"index\":0,\"delta\":{delta},\"finish_reason\":{finish}}}]}}\n\n"
                )
            };
            let open = r#"{"tool_calls":[{"index":0,"id":"call_e","type":"function","function":{"name":"shell","arguments":""}}]}"#;
            let finish = chunk("{}", "\"tool_calls\"");
            for (label, stream, expected) in [
                (
                    "legacy function_call",
                    chunk(
                        r#"{"function_call":{"name":"shell","arguments":"{}"}}"#,
                        "null",
                    ) + &finish,
                    "unsupported",
                ),
                (
                    "missing index",
                    chunk(
                        r#"{"tool_calls":[{"id":"call_e","type":"function","function":{"name":"shell","arguments":"{}"}}]}"#,
                        "null",
                    ) + &finish,
                    "unsupported",
                ),
                (
                    "renamed call",
                    chunk(open, "null")
                        + &chunk(
                            r#"{"tool_calls":[{"index":0,"function":{"name":"exec","arguments":"{}"}}]}"#,
                            "null",
                        )
                        + &finish,
                    "conflict",
                ),
                (
                    "orphan delta",
                    chunk(
                        r#"{"tool_calls":[{"index":3,"function":{"arguments":"{}"}}]}"#,
                        "null",
                    ) + &finish,
                    "orphan",
                ),
            ] {
                let kind = only_failure(&sse(WireFormat::OpenAiChatCompletions, &stream))?;
                let matched = match expected {
                    "unsupported" => {
                        matches!(kind, ItemFailureKind::UnsupportedRepresentation { .. })
                    }
                    "conflict" => matches!(
                        &kind,
                        ItemFailureKind::IdentifierConflict { identifier }
                            if identifier.contains("choice 0 tool_calls[0]")
                    ),
                    _ => matches!(
                        &kind,
                        ItemFailureKind::OrphanRepresentation { detail }
                            if detail == "choice 0 tool_calls[3]"
                    ),
                };
                if !matched {
                    return Err(format!("Chat {label}: {kind:?}").into());
                }
            }

            // `n = 2`: each chunk carries one choice, keyed by its `index`
            // rather than its array position; equal tool indexes of different
            // choices never collide, and each choice finishes on its own.
            let choice = |index: u32, delta: &str, finish: &str| {
                format!(
                    "data: {{\"id\":\"chatcmpl-e\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{{\"index\":{index},\"delta\":{delta},\"finish_reason\":{finish}}}]}}\n\n"
                )
            };
            let open_as = |id: &str| {
                format!(
                    r#"{{"tool_calls":[{{"index":0,"id":"{id}","type":"function","function":{{"name":"shell","arguments":""}}}}]}}"#
                )
            };
            let args = |text: &str| {
                format!(r#"{{"tool_calls":[{{"index":0,"function":{{"arguments":"{text}"}}}}]}}"#)
            };
            let stream = choice(1, &open_as("call_b"), "null")
                + &choice(0, &open_as("call_a"), "null")
                + &choice(1, &args(r#"{\"n\":1}"#), "null")
                + &choice(0, &args(r#"{\"n\":0}"#), "null")
                + &choice(1, "{}", "\"tool_calls\"")
                + &choice(0, "{}", "\"tool_calls\"");
            let events = sse(WireFormat::OpenAiChatCompletions, &stream);
            let calls: Vec<_> = tool_items(&events)
                .iter()
                .map(|i| {
                    (
                        i.identity.position.choice,
                        i.identity.call_id.clone(),
                        json_value(i).0,
                    )
                })
                .collect();
            let expected = vec![
                (1, Some("call_b".to_owned()), r#"{"n":1}"#.to_owned()),
                (0, Some("call_a".to_owned()), r#"{"n":0}"#.to_owned()),
            ];
            if !failures(&events).is_empty() || calls != expected {
                return Err(format!("two choices: {calls:?} {:?}", failures(&events)).into());
            }

            // In-stream provider errors terminate only the open items, with
            // the provider's reason, in every format.
            let chat_error = chunk(open, "null")
                + "data: {\"error\":{\"message\":\"The server is overloaded\",\"type\":\"server_error\",\"param\":null,\"code\":null}}\n\n";
            let responses_error = concat!(
                "event: response.output_item.added\n",
                r#"data: {"type":"response.output_item.added","sequence_number":0,"output_index":0,"item":{"id":"fc_e","type":"function_call","status":"in_progress","arguments":"","call_id":"call_e","name":"shell"}}"#,
                "\n\nevent: error\n",
                r#"data: {"type":"error","sequence_number":1,"code":"server_error","message":"The server had an error","param":null}"#,
                "\n\n"
            )
            .to_owned();
            let responses_failed = concat!(
                "event: response.output_item.added\n",
                r#"data: {"type":"response.output_item.added","sequence_number":0,"output_index":0,"item":{"id":"fc_e","type":"function_call","status":"in_progress","arguments":"","call_id":"call_e","name":"shell"}}"#,
                "\n\nevent: response.failed\n",
                r#"data: {"type":"response.failed","sequence_number":1,"response":{"id":"resp_e","object":"response","created_at":1,"status":"failed","error":{"code":"server_error","message":"Rate limited upstream"},"output":[]}}"#,
                "\n\n"
            )
            .to_owned();
            let gemini_text = "data: {\"candidates\": [{\"content\": {\"parts\": [{\"text\": \"Partial\"}],\"role\": \"model\"},\"index\": 0}],\"responseId\": \"r1\"}\r\n\r\n";
            let gemini_error = gemini_text.to_owned()
                + "data: {\"error\": {\"code\": 500,\"message\": \"Internal error\",\"status\": \"INTERNAL\"}}\r\n\r\n";
            let gemini_blocked = gemini_text.to_owned()
                + "data: {\"promptFeedback\": {\"blockReason\": \"SAFETY\"},\"responseId\": \"r1\"}\r\n\r\n";
            for (label, format, stream, reason) in [
                (
                    "chat",
                    WireFormat::OpenAiChatCompletions,
                    chat_error,
                    "The server is overloaded",
                ),
                (
                    "responses error",
                    WireFormat::OpenAiResponses,
                    responses_error,
                    "The server had an error",
                ),
                (
                    "responses failed",
                    WireFormat::OpenAiResponses,
                    responses_failed,
                    "Rate limited upstream",
                ),
                (
                    "gemini error",
                    WireFormat::GeminiGenerateContent,
                    gemini_error,
                    "INTERNAL",
                ),
                (
                    "gemini blocked",
                    WireFormat::GeminiGenerateContent,
                    gemini_blocked,
                    "blockReason SAFETY",
                ),
            ] {
                let events = sse(format, &stream);
                let kind = only_failure(&events)?;
                let lifecycle = events.iter().any(|e| matches!(e, AssemblyEvent::Lifecycle(l)
                    if matches!(l.kind, LifecycleKind::ProviderError | LifecycleKind::ResponseFailed)));
                if kind
                    != (ItemFailureKind::ProviderTerminated {
                        reason: reason.to_owned(),
                    })
                    || !lifecycle
                {
                    return Err(format!("{label}: {kind:?}").into());
                }
            }
            // A non-streaming error body yields the error and no item.
            for (format, body) in [
                (
                    WireFormat::OpenAiChatCompletions,
                    r#"{"error":{"message":"Invalid model","type":"invalid_request_error"}}"#,
                ),
                (
                    WireFormat::OpenAiResponses,
                    r#"{"error":{"message":"Invalid model","type":"invalid_request_error"}}"#,
                ),
                (
                    WireFormat::AnthropicMessages,
                    r#"{"type":"error","error":{"type":"invalid_request_error","message":"Invalid model"}}"#,
                ),
                (
                    WireFormat::GeminiGenerateContent,
                    r#"{"error":{"code":400,"message":"Invalid model","status":"INVALID_ARGUMENT"}}"#,
                ),
            ] {
                let events = run_cuts(format, Transport::Json, limits, body.as_bytes(), &[], now);
                let errors = events
                    .iter()
                    .filter(|e| matches!(e, AssemblyEvent::Lifecycle(l) if l.kind == LifecycleKind::ProviderError))
                    .count();
                if errors != 1 || !completed(&events).is_empty() || !failures(&events).is_empty() {
                    return Err(format!("{format:?} error body: {events:?}").into());
                }
            }

            // Non-streaming Chat: an explicit `"function_call": null` is not a
            // legacy call (older API versions send it), and `null` delta
            // fields are ignored in streams; a real legacy function_call is
            // refused.
            let chat_json = fixture_named("openai_chat_tools.json");
            let body = String::from_utf8(bytes_of(chat_json))?;
            let with_null = body.replacen(
                "\"refusal\": null,",
                "\"refusal\": null,\n      \"function_call\": null,",
                1,
            );
            if with_null == body {
                return Err("chat JSON rewrite did not apply".into());
            }
            let events = run_cuts(
                chat_json.format,
                chat_json.transport,
                limits,
                with_null.as_bytes(),
                &[],
                now,
            );
            if !failures(&events).is_empty() || tool_items(&events).len() != 2 {
                return Err(format!("function_call null: {:?}", failures(&events)).into());
            }
            let legacy = body.replacen(
                "\"refusal\": null,",
                "\"refusal\": null,\n      \"function_call\": {\"name\": \"shell\", \"arguments\": \"{}\"},",
                1,
            );
            let events = run_cuts(
                chat_json.format,
                chat_json.transport,
                limits,
                legacy.as_bytes(),
                &[],
                now,
            );
            if !failures(&events)
                .iter()
                .any(|f| matches!(f.kind, ItemFailureKind::UnsupportedRepresentation { .. }))
            {
                return Err("a legacy function_call body was not refused".into());
            }
            let null_delta = chunk(
                r#"{"function_call":null,"tool_calls":null,"content":null}"#,
                "null",
            ) + &chunk(open, "null")
                + &finish;
            let events = sse(WireFormat::OpenAiChatCompletions, &null_delta);
            if !failures(&events).is_empty() || tool_items(&events).len() != 1 {
                return Err(format!("null delta fields: {:?}", failures(&events)).into());
            }

            // Some OpenAI-compatible providers put the first argument fragment
            // in the opening delta.
            let eager = chunk(
                r#"{"tool_calls":[{"index":0,"id":"call_e","type":"function","function":{"name":"shell","arguments":"{\"a\":"}}]}"#,
                "null",
            ) + &chunk(
                r#"{"tool_calls":[{"index":0,"function":{"arguments":"1}"}}]}"#,
                "null",
            ) + &finish;
            let items = tool_items(&sse(WireFormat::OpenAiChatCompletions, &eager));
            if items.len() != 1 || json_value(&items[0]).0 != r#"{"a":1}"# {
                return Err(format!("arguments in the opening delta: {items:?}").into());
            }

            // An undecodable or over-limit frame while a call is open fails that
            // call; the same frame with nothing open fails nothing.
            let garbage = "data: {\"choices\": [\n\n";
            let deep = format!("data: {}1{}\n\n", "[".repeat(80), "]".repeat(80));
            for (label, bad) in [("undecodable", garbage.to_owned()), ("over-limit", deep)] {
                let during = chunk(open, "null") + &bad + &finish;
                let kind = only_failure(&sse(WireFormat::OpenAiChatCompletions, &during))?;
                let matched = match label {
                    "undecodable" => matches!(kind, ItemFailureKind::UndecodableFrame { .. }),
                    _ => {
                        matches!(kind, ItemFailureKind::LimitExceeded(v) if v.limit == LimitKind::JsonDepth)
                    }
                };
                if !matched {
                    return Err(format!("{label} frame during a call: {kind:?}").into());
                }
                let before = bad.clone()
                    + &chunk(open, "null")
                    + &chunk(
                        r#"{"tool_calls":[{"index":0,"function":{"arguments":"{}"}}]}"#,
                        "null",
                    )
                    + &finish;
                let events = sse(WireFormat::OpenAiChatCompletions, &before);
                if !failures(&events).is_empty() || tool_items(&events).len() != 1 {
                    return Err(
                        format!("{label} frame before a call: {:?}", failures(&events)).into(),
                    );
                }
                if !frames(&events).iter().any(|f| matches!(f.kind, FrameKind::Undecodable { .. }))
                {
                    return Err(format!("{label} frame was not preserved as undecodable").into());
                }
            }

            // Responses: the first argument fragment carried by
            // output_item.added, the rest by a delta.
            let item = r#"{"id":"fc_e","type":"function_call","status":"in_progress","arguments":"{\"a\":","call_id":"call_e","name":"shell"}"#;
            let done = item
                .replace("in_progress", "completed")
                .replace(r#""arguments":"{\"a\":""#, r#""arguments":"{\"a\":1}""#);
            let stream = format!(
                "event: response.output_item.added\ndata: {{\"type\":\"response.output_item.added\",\"sequence_number\":0,\"output_index\":0,\"item\":{item}}}\n\nevent: response.function_call_arguments.delta\ndata: {{\"type\":\"response.function_call_arguments.delta\",\"sequence_number\":1,\"item_id\":\"fc_e\",\"output_index\":0,\"delta\":\"1}}\"}}\n\nevent: response.output_item.done\ndata: {{\"type\":\"response.output_item.done\",\"sequence_number\":2,\"output_index\":0,\"item\":{done}}}\n\n"
            );
            let events = sse(WireFormat::OpenAiResponses, &stream);
            let items = tool_items(&events);
            if !failures(&events).is_empty()
                || items.len() != 1
                || json_value(&items[0]).0 != r#"{"a":1}"#
            {
                return Err(format!(
                    "arguments in output_item.added: {items:?} {:?}",
                    failures(&events)
                )
                .into());
            }
            // A function_call without call_id is refused, streamed or not.
            let no_call_id = stream.replace(r#""call_id":"call_e","#, "");
            let kind = only_failure(&sse(WireFormat::OpenAiResponses, &no_call_id))?;
            if !matches!(kind, ItemFailureKind::UnsupportedRepresentation { .. }) {
                return Err(format!("Responses call without call_id: {kind:?}").into());
            }
            let body = r#"{"id":"resp_e","object":"response","status":"completed","output":[{"id":"fc_e","type":"function_call","status":"completed","arguments":"{}","name":"shell"}]}"#;
            let events = run_cuts(
                WireFormat::OpenAiResponses,
                Transport::Json,
                limits,
                body.as_bytes(),
                &[],
                now,
            );
            let kind = only_failure(&events)?;
            if !matches!(kind, ItemFailureKind::UnsupportedRepresentation { .. }) {
                return Err(format!("Responses JSON call without call_id: {kind:?}").into());
            }

            // Responses message text: a refusal part, a part whose start
            // already carries text, an annotation, and modelled opaque events.
            let ev = |n: u32, ty: &str, body: &str| {
                format!(
                    "event: {ty}\ndata: {{\"type\":\"{ty}\",\"sequence_number\":{n},{body}}}\n\n"
                )
            };
            let msg = r#""item_id":"msg_e","output_index":0"#;
            let stream = [
                ev(0, "response.output_item.added", r#""output_index":0,"item":{"id":"msg_e","type":"message","status":"in_progress","content":[],"role":"assistant"}"#),
                ev(1, "response.content_part.added", &format!(r#"{msg},"content_index":0,"part":{{"type":"output_text","annotations":[],"text":"Hel"}}"#)),
                ev(2, "response.output_text.delta", &format!(r#"{msg},"content_index":0,"delta":"lo""#)),
                ev(3, "response.output_text.annotation.added", &format!(r#"{msg},"content_index":0,"annotation_index":0,"annotation":{{"type":"url_citation","url":"https://example.com","start_index":0,"end_index":5,"title":"x"}}"#)),
                ev(4, "response.reasoning_summary_text.delta", r#""item_id":"rs_e","output_index":1,"summary_index":0,"delta":"thinking""#),
                ev(5, "response.output_text.done", &format!(r#"{msg},"content_index":0,"text":"Hello""#)),
                ev(6, "response.content_part.done", &format!(r#"{msg},"content_index":0,"part":{{"type":"output_text","annotations":[],"text":"Hello"}}"#)),
                ev(7, "response.content_part.added", &format!(r#"{msg},"content_index":1,"part":{{"type":"refusal","refusal":""}}"#)),
                ev(8, "response.refusal.delta", &format!(r#"{msg},"content_index":1,"delta":"I can't""#)),
                ev(9, "response.refusal.done", &format!(r#"{msg},"content_index":1,"refusal":"I can't""#)),
                ev(10, "response.content_part.done", &format!(r#"{msg},"content_index":1,"part":{{"type":"refusal","refusal":"I can't"}}"#)),
                ev(11, "response.output_item.done", r#""output_index":0,"item":{"id":"msg_e","type":"message","status":"completed","content":[{"type":"output_text","annotations":[],"text":"Hello"},{"type":"refusal","refusal":"I can't"}],"role":"assistant"}"#),
            ]
            .concat();
            let events = sse(WireFormat::OpenAiResponses, &stream);
            let texts: Vec<_> = completed(&events)
                .iter()
                .filter_map(|i| {
                    i.text().map(|t| (t.channel, t.text.clone(), i.identity.position.content_index))
                })
                .collect();
            let expected = vec![
                (
                    ah_active_proxy::TextChannel::Output,
                    "Hello".to_owned(),
                    Some(0),
                ),
                (
                    ah_active_proxy::TextChannel::Refusal,
                    "I can't".to_owned(),
                    Some(1),
                ),
            ];
            if !failures(&events).is_empty() || texts != expected {
                return Err(
                    format!("Responses message parts: {texts:?} {:?}", failures(&events)).into(),
                );
            }
            // Each part completes at its own content_part.done after start,
            // delta, and done; the message's output_item.done echoes each once.
            let all_frames = frames(&events);
            for item in completed(&events) {
                let roles: Vec<_> = item.representations.iter().map(|r| r.role).collect();
                let terminal = item.representations.last().ok_or("no representation")?;
                let terminal_event = all_frames[terminal.frame.0 as usize].kind.clone();
                if roles.first() != Some(&RepresentationRole::Start)
                    || !roles.contains(&RepresentationRole::Delta)
                    || !roles.contains(&RepresentationRole::ContentDone)
                    || terminal_event
                        != (FrameKind::Event {
                            event: Some("response.content_part.done".to_owned()),
                            data_type: "response.content_part.done".to_owned(),
                        })
                {
                    return Err(format!(
                        "{} roles {roles:?} ending at {terminal_event:?}",
                        item.item_ref
                    )
                    .into());
                }
            }
            let last = all_frames.last().ok_or("no frames")?;
            let echoes: Vec<_> = last.carries.iter().map(|c| (c.role, c.pointer.clone())).collect();
            if echoes
                != [
                    (RepresentationRole::Echo, "/item/content/0".to_owned()),
                    (RepresentationRole::Echo, "/item/content/1".to_owned()),
                ]
            {
                return Err(format!("message echoes {echoes:?}").into());
            }
            let opaque = all_frames
                .iter()
                .find(|f| String::from_utf8_lossy(&f.raw).contains("reasoning_summary_text"))
                .ok_or("no reasoning frame")?;
            if !matches!(&opaque.kind, FrameKind::Event { data_type, .. } if data_type == "response.reasoning_summary_text.delta")
                || !opaque.carries.is_empty()
            {
                return Err(format!("modelled opaque event: {:?}", opaque.kind).into());
            }

            // Gemini: text resumes after a function call as a second text item.
            let gemini_chunk = |parts: &str, finish: &str| {
                format!(
                    "data: {{\"candidates\": [{{\"content\": {{\"parts\": [{parts}],\"role\": \"model\"}},{finish}\"index\": 0}}],\"responseId\": \"r1\"}}\r\n\r\n"
                )
            };
            let stream = gemini_chunk(r#"{"text": "Before"}"#, "")
                + &gemini_chunk(
                    r#"{"functionCall": {"name": "list_directory", "args": {}}}"#,
                    "",
                )
                + &gemini_chunk(r#"{"text": "After"}"#, "")
                + &gemini_chunk(r#"{"text": " call"}"#, r#""finishReason": "STOP","#);
            let events = sse(WireFormat::GeminiGenerateContent, &stream);
            let runs: Vec<_> = completed(&events)
                .iter()
                .filter_map(|i| i.text().map(|t| (i.identity.position.index, t.text.clone())))
                .collect();
            if !failures(&events).is_empty()
                || runs != [(0, "Before".to_owned()), (1, "After call".to_owned())]
            {
                return Err(format!("Gemini text runs {runs:?} {:?}", failures(&events)).into());
            }

            // Abort with an unterminated event keeps every received byte.
            let fixture = fixture_named("openai_chat_tools.sse");
            let input = bytes_of(fixture);
            let cut = input.len() / 2 + 3;
            let mut assembler = assembler(fixture.format, fixture.transport, limits);
            let mut events = assembler.push(&input[..cut], now);
            events.extend(assembler.abort(AbortCause::UpstreamCancelled));
            assert_lossless(&events, &input[..cut])?;
            if frames(&events).last().map(|f| f.kind.clone()) != Some(FrameKind::Trailing)
                || failures(&events).iter().any(|f| {
                    f.kind
                        != (ItemFailureKind::Cancelled {
                            cause: AbortCause::UpstreamCancelled,
                        })
                })
                || failures(&events).is_empty()
            {
                return Err("abort lost bytes or cancellation state".into());
            }
            // Nothing is decoded after an abort; later bytes pass through.
            let late = assembler.push(&input[cut..], now);
            let mut whole = events.clone();
            whole.extend(late.clone());
            if late.is_empty()
                || late
                    .iter()
                    .any(|e| !matches!(e, AssemblyEvent::Frame(f) if f.kind == FrameKind::Bypass))
                || assert_lossless(&whole, &input).is_err()
            {
                return Err(format!("decoded after abort: {late:?}").into());
            }

            // Tool-only selection buffers no text: text frames carry nothing.
            let events = run_selected(
                fixture.format,
                fixture.transport,
                limits,
                ItemSelection::TOOL_CALLS,
                &input,
                &[],
                now,
            );
            if completed(&events).iter().any(|i| i.text().is_some())
                || tool_items(&events).len() != 2
            {
                return Err("tool-only selection assembled text".into());
            }
            let carried_text = frames(&events)
                .iter()
                .filter(|f| String::from_utf8_lossy(&f.raw).contains("\"content\":\" the sources"))
                .any(|f| !f.carries.is_empty());
            if carried_text {
                return Err("a text-only frame was held under tool-only selection".into());
            }
            writeln!(log, "edge representations: ok")?;
            Ok(())
        },
    );
}

/// Lifecycle transitions, verbatim and normalized usage, argument carriers,
/// and the public accessors report exactly what each provider sent.
#[test]
fn lifecycle_usage_and_accessors_are_reported_exactly() {
    run_logged(
        "lifecycle_usage_and_accessors_are_reported_exactly",
        |log| {
            use ah_active_proxy::{ArgumentCarrier, NormalizedUsage};
            use ah_domain_types::active_proxy::ItemKind;

            let now = Instant::now();
            let limits = AssemblyLimits::default();
            let usage = |input, output, read, write, reasoning, total| NormalizedUsage {
                input_tokens: input,
                output_tokens: output,
                cache_read_tokens: read,
                cache_write_tokens: write,
                reasoning_tokens: reasoning,
                total_tokens: total,
            };
            let chat_usage = usage(Some(4127), Some(131), Some(3968), None, Some(0), Some(4258));
            let responses_usage = usage(
                Some(9241),
                Some(412),
                Some(8960),
                None,
                Some(192),
                Some(9653),
            );
            let gemini_usage = usage(
                Some(8123),
                Some(96),
                Some(7680),
                None,
                Some(192),
                Some(8411),
            );
            let gemini_partial = usage(Some(8123), None, Some(7680), None, None, Some(8123));
            let anthropic_start = usage(Some(3), Some(8), Some(21054), Some(1847), None, None);
            let anthropic_delta = usage(None, Some(287), None, None, None, None);
            let anthropic_body = usage(Some(3), Some(287), Some(21054), Some(1847), None, None);
            use LifecycleKind::*;
            // (fixture, expected lifecycle with details, expected normalized usage)
            type Expectation = (
                &'static str,
                Vec<(LifecycleKind, Option<&'static str>)>,
                Vec<NormalizedUsage>,
            );
            let expectations: Vec<Expectation> = vec![
                (
                    "openai_chat_tools.sse",
                    vec![
                        (ResponseStarted, None),
                        (FinishReason, Some("tool_calls")),
                        (DoneSentinel, None),
                    ],
                    vec![chat_usage],
                ),
                (
                    "openai_chat_tools.json",
                    vec![(ResponseStarted, None), (FinishReason, Some("tool_calls"))],
                    vec![chat_usage],
                ),
                (
                    "openai_responses_tools.sse",
                    vec![
                        (ResponseStarted, Some("in_progress")),
                        (ResponseInProgress, Some("in_progress")),
                        (ResponseCompleted, Some("completed")),
                    ],
                    vec![responses_usage],
                ),
                (
                    "openai_responses_tools.json",
                    vec![
                        (ResponseStarted, Some("completed")),
                        (ResponseCompleted, Some("completed")),
                    ],
                    vec![responses_usage],
                ),
                (
                    "anthropic_messages_tools.sse",
                    vec![
                        (ResponseStarted, None),
                        (KeepAlive, None),
                        (FinishReason, Some("tool_use")),
                        (ResponseCompleted, None),
                    ],
                    vec![anthropic_start, anthropic_delta],
                ),
                (
                    "anthropic_messages_tools.json",
                    vec![
                        (ResponseStarted, None),
                        (FinishReason, Some("tool_use")),
                        (ResponseCompleted, None),
                    ],
                    vec![anthropic_body],
                ),
                (
                    "gemini_generate_content_tools.sse",
                    vec![(ResponseStarted, None), (FinishReason, Some("STOP"))],
                    vec![gemini_partial, gemini_partial, gemini_partial, gemini_usage],
                ),
                (
                    "gemini_generate_content_tools.json",
                    vec![(ResponseStarted, None), (FinishReason, Some("STOP"))],
                    vec![gemini_usage],
                ),
            ];
            for (name, lifecycle, usages) in expectations {
                let fixture = fixture_named(name);
                let events = run_whole(fixture, limits, now);
                let seen: Vec<(LifecycleKind, Option<String>)> = events
                    .iter()
                    .filter_map(|e| match e {
                        AssemblyEvent::Lifecycle(l) => Some((l.kind.clone(), l.detail.clone())),
                        _ => None,
                    })
                    .collect();
                let expected: Vec<(LifecycleKind, Option<String>)> =
                    lifecycle.into_iter().map(|(k, d)| (k, d.map(str::to_owned))).collect();
                if seen != expected {
                    return Err(format!("{name}: lifecycle {seen:?}, expected {expected:?}").into());
                }
                let lifecycle_ids: BTreeSet<Option<String>> = events
                    .iter()
                    .filter_map(|e| match e {
                        AssemblyEvent::Lifecycle(l) => Some(l.response_id.clone()),
                        _ => None,
                    })
                    .collect();
                if lifecycle_ids
                    != BTreeSet::from([Some(response_id_of(fixture.format).to_owned())])
                {
                    return Err(format!("{name}: lifecycle response ids {lifecycle_ids:?}").into());
                }
                let reports: Vec<_> = events
                    .iter()
                    .filter_map(|e| match e {
                        AssemblyEvent::Usage(u) => Some(u.clone()),
                        _ => None,
                    })
                    .collect();
                let normalized: Vec<NormalizedUsage> =
                    reports.iter().map(|u| u.normalized).collect();
                if normalized != usages {
                    return Err(format!("{name}: usage {normalized:?}").into());
                }
                for report in &reports {
                    let frame = frames(&events)
                        .into_iter()
                        .find(|f| f.id == report.frame)
                        .ok_or("usage frame")?
                        .clone();
                    // The verbatim copy is a sub-document of its own frame.
                    let verbatim = report.provider_fields.to_string();
                    let text = String::from_utf8_lossy(&frame.raw).into_owned();
                    let data: Vec<&str> = text
                        .lines()
                        .filter_map(|l| l.trim_end_matches('\r').strip_prefix("data: "))
                        .collect();
                    let raw: serde_json::Value =
                        serde_json::from_str(if data.is_empty() { &text } else { data[0] })?;
                    if !json_contains(&raw, &report.provider_fields) {
                        return Err(format!(
                            "{name}: usage {verbatim} is not verbatim from {}",
                            frame.id
                        )
                        .into());
                    }
                }
                for item in completed(&events) {
                    if item.kind() != item.body.kind()
                        || (item.tool_call().is_some()) != (item.kind() == ItemKind::ToolCall)
                        || (item.text().is_some()) != (item.kind() == ItemKind::Text)
                    {
                        return Err(format!(
                            "{name}: kind accessors disagree for {}",
                            item.item_ref
                        )
                        .into());
                    }
                    if let Some(ToolInput::Json(arguments)) = item.tool_call().map(|c| &c.input) {
                        let expected = match item.format {
                            WireFormat::OpenAiChatCompletions | WireFormat::OpenAiResponses => {
                                ArgumentCarrier::JsonString
                            }
                            _ => ArgumentCarrier::JsonValue,
                        };
                        let reparsed: Option<serde_json::Value> =
                            serde_json::from_str(arguments.text()).ok();
                        if arguments.carrier() != expected || reparsed.as_ref() != arguments.value()
                        {
                            return Err(format!("{name}: carrier/text of {}", item.item_ref).into());
                        }
                    }
                }
                writeln!(log, "{name}: lifecycle, usage, and accessors exact")?;
            }

            // Accessors of the assembler and the gate.
            let fixture = fixture_named("openai_responses_interleaved.sse");
            let input = bytes_of(fixture);
            let mut assembler = assembler(fixture.format, fixture.transport, limits);
            if assembler.format() != fixture.format || assembler.transport() != fixture.transport {
                return Err("assembler accessors".into());
            }
            let half = input.len() / 2;
            let mut gate = ReleaseGate::new();
            let mut released = 0_usize;
            let events = assembler.push(&input[..half], now);
            if assembler.open_items() != 2 || !assembler.push(&[], now).is_empty() {
                return Err(format!("open items mid-stream {}", assembler.open_items()).into());
            }
            for event in &events {
                if let AssemblyEvent::Frame(frame) = event {
                    released += gate.admit(frame.clone()).len();
                }
            }
            let held: u64 = frames(&events).iter().skip(released).map(|f| f.raw.len() as u64).sum();
            if gate.held_bytes() != held || gate.held_frames() != frames(&events).len() - released {
                return Err(
                    format!("gate holds {} bytes, expected {held}", gate.held_bytes()).into(),
                );
            }
            let blocking = gate.blocking_items();
            if blocking.len() != 1 {
                return Err(format!("blocking items {blocking:?}").into());
            }
            let after = gate.resolve(blocking[0]);
            if after.is_empty() || gate.blocking_items().contains(&blocking[0]) {
                return Err("resolving the blocking item released nothing".into());
            }
            let mut rest = assembler.push(&input[half..], now);
            rest.extend(assembler.finish(now));
            if assembler.open_items() != 0 || completed(&rest).len() != 2 {
                return Err(format!("open items at end {}", assembler.open_items()).into());
            }

            // Display forms used in diagnostics.
            if ItemRef(3).to_string() != "item#3"
                || ah_active_proxy::FrameId(7).to_string() != "frame#7"
            {
                return Err("display forms".into());
            }
            let span = ah_active_proxy::ByteSpan { start: 5, end: 9 };
            let empty = ah_active_proxy::ByteSpan { start: 5, end: 5 };
            if span.len() != 4 || span.is_empty() || !empty.is_empty() {
                return Err("byte span".into());
            }
            let defaults = AssemblyLimits::default();
            if defaults
                != (AssemblyLimits {
                    max_item_bytes: 4 * 1024 * 1024,
                    max_frame_bytes: 16 * 1024 * 1024,
                    max_json_depth: 64,
                    max_json_tokens: 1_000_000,
                    max_open_items: 64,
                    max_buffering: Duration::from_secs(120),
                })
                || defaults.max_item_bytes != 4_194_304
                || defaults.max_frame_bytes != 16_777_216
            {
                return Err(format!("default limits {defaults:?}").into());
            }
            Ok(())
        },
    );
}

/// Whether `haystack` contains `needle` as one of its sub-values.
fn json_contains(haystack: &serde_json::Value, needle: &serde_json::Value) -> bool {
    if haystack == needle {
        return true;
    }
    match haystack {
        serde_json::Value::Object(map) => map.values().any(|v| json_contains(v, needle)),
        serde_json::Value::Array(items) => items.iter().any(|v| json_contains(v, needle)),
        _ => false,
    }
}

/// A failed item releases its open-item slot, limits are exclusive upper
/// bounds, and JSON shape limits apply to JSON arguments only.
#[test]
fn failed_items_release_capacity_and_limits_are_exact_bounds() {
    run_logged(
        "failed_items_release_capacity_and_limits_are_exact_bounds",
        |log| {
            let now = Instant::now();
            let defaults = AssemblyLimits::default();

            // Two sequential tool_use blocks under a one-item limit: the first
            // fails (an unmodelled delta), and its slot is free for the second.
            let fixture = fixture_named("anthropic_messages_tools.sse");
            let text = String::from_utf8(bytes_of(fixture))?;
            let marker = "{\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\"}}";
            let broken = text.replacen(marker, "{\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"server_delta\"}}", 1);
            if broken == text {
                return Err("fixture lost its empty first fragment".into());
            }
            let one = AssemblyLimits {
                max_open_items: 1,
                ..defaults
            };
            let mut assembler = ItemAssembler::new(
                fixture.format,
                fixture.transport,
                one,
                ItemSelection::TOOL_CALLS,
            );
            let mut events = Vec::new();
            for block in broken.split_inclusive("\n\n") {
                events.extend(assembler.push(block.as_bytes(), now));
                if !failures(&events).is_empty() && assembler.open_items() > 1 {
                    return Err("a failed item kept its open slot".into());
                }
            }
            events.extend(assembler.finish(now));
            let failed = failures(&events);
            let names: Vec<_> = tool_items(&events)
                .iter()
                .filter_map(|i| i.tool_call().map(|c| c.name.clone()))
                .collect();
            if failed.len() != 1
                || !matches!(
                    failed[0].kind,
                    ItemFailureKind::UnknownRepresentation { .. }
                )
                || names != ["Write"]
                || assembler.open_items() != 0
            {
                return Err(
                    format!("capacity after failure: {failed:?}, completed {names:?}").into(),
                );
            }

            // Buffering exactly the limit is allowed; one millisecond more is not.
            let fixture = fixture_named("openai_chat_tools.sse");
            let input = bytes_of(fixture);
            let limits = AssemblyLimits {
                max_buffering: Duration::from_secs(120),
                ..defaults
            };
            for (stall, fails) in [
                (Duration::from_secs(120), false),
                (Duration::from_millis(120_001), true),
            ] {
                let mut assembler = ItemAssembler::new(
                    fixture.format,
                    fixture.transport,
                    limits,
                    ItemSelection::ALL,
                );
                let half = input.len() / 2;
                let mut events = assembler.push(&input[..half], now);
                events.extend(assembler.poll(now + stall));
                events.extend(assembler.push(&input[half..], now + stall));
                events.extend(assembler.finish(now + stall));
                let failed = failures(&events);
                let expired = failed.iter().all(|f| {
                    f.kind
                        == ItemFailureKind::LimitExceeded(LimitViolation {
                            limit: LimitKind::BufferingDuration,
                            maximum: 120_000,
                            observed: 120_001,
                        })
                });
                if fails == failed.is_empty() || !expired {
                    return Err(format!("stall {stall:?}: {failed:?}").into());
                }
            }

            // Text and free-form input are not JSON documents: a long prose text
            // completes under a token limit far below its word count.
            let words = (0..500).map(|n| format!("word{n}")).collect::<Vec<_>>().join(" ");
            let chunk = |delta: serde_json::Value, finish: Option<&str>| {
                let body = serde_json::json!({
                    "id": "chatcmpl-prose", "object": "chat.completion.chunk", "created": 1, "model": "m",
                    "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
                });
                format!("data: {body}\n\n")
            };
            let mut stream = chunk(
                serde_json::json!({"role": "assistant", "content": ""}),
                None,
            );
            for part in fragments(&words, 40) {
                stream += &chunk(serde_json::json!({"content": part}), None);
            }
            stream += &chunk(serde_json::json!({}), Some("stop"));
            let limits = AssemblyLimits {
                max_json_tokens: 300,
                ..defaults
            };
            let events = run_cuts(
                WireFormat::OpenAiChatCompletions,
                Transport::Sse,
                limits,
                stream.as_bytes(),
                &[],
                now,
            );
            let texts: Vec<_> = completed(&events)
                .iter()
                .filter_map(|i| i.text().map(|t| t.text.clone()))
                .collect();
            if !failures(&events).is_empty() || texts != [words.clone()] {
                return Err(format!("prose under a token limit: {:?}", failures(&events)).into());
            }
            // JSON buffering starts at the first body byte, not at an empty
            // push; an aborted JSON body is emitted whole.
            let json = fixture_named("anthropic_messages_tools.json");
            let body = bytes_of(json);
            let limits = AssemblyLimits {
                max_buffering: Duration::from_secs(120),
                ..defaults
            };
            let mut early =
                ItemAssembler::new(json.format, json.transport, limits, ItemSelection::ALL);
            let mut events = early.push(&[], now);
            events.extend(early.poll(now));
            events.extend(early.push(&body, now + Duration::from_secs(300)));
            events.extend(early.finish(now + Duration::from_secs(300)));
            if events != run_whole(json, limits, now) {
                return Err("an empty push started the JSON buffering clock".into());
            }
            let mut aborted =
                ItemAssembler::new(json.format, json.transport, limits, ItemSelection::ALL);
            let mut events = aborted.push(&body[..body.len() / 2], now);
            events.extend(aborted.abort(AbortCause::DownstreamDisconnect));
            assert_lossless(&events, &body[..body.len() / 2])?;
            let mut idle =
                ItemAssembler::new(json.format, json.transport, limits, ItemSelection::ALL);
            if !idle.abort(AbortCause::DownstreamDisconnect).is_empty() {
                return Err("aborting an empty JSON body emitted events".into());
            }
            writeln!(
                log,
                "capacity release, exact duration bound, prose not metered: ok"
            )?;
            Ok(())
        },
    );
}

// ----------------------------------------------------------------- helpers

/// async-openai 0.29 models `custom_tool_call` only as a standalone
/// `CustomToolCallOutput`, not inside a response's `output` list. Validate
/// each such item through that type and return the payload without them for
/// the enclosing type, plus how many items were validated.
fn split_custom_tool_calls(payload: &str) -> Result<(String, usize), Box<dyn Error>> {
    use async_openai::types::responses::CustomToolCallOutput;

    let mut value: serde_json::Value = serde_json::from_str(payload)?;
    let mut validated = 0;
    for pointer in ["/output", "/response/output"] {
        if let Some(items) = value.pointer_mut(pointer).and_then(|v| v.as_array_mut()) {
            for item in items.iter().filter(|i| i["type"] == "custom_tool_call") {
                serde_json::from_value::<CustomToolCallOutput>(item.clone())?;
                validated += 1;
            }
            items.retain(|i| i["type"] != "custom_tool_call");
        }
    }
    if let Some(item) = value.get("item").filter(|i| i["type"] == "custom_tool_call") {
        serde_json::from_value::<CustomToolCallOutput>(item.clone())?;
        validated += 1;
        value["item"] = serde_json::json!({
            "id": "placeholder", "type": "function_call", "status": "completed",
            "arguments": "{}", "call_id": "placeholder", "name": "placeholder"
        });
    }
    Ok((value.to_string(), validated))
}

/// SSE `data` payloads of a fixture (one `data:` line per event).
fn sse_payloads(input: &[u8]) -> Result<Vec<String>, Box<dyn Error>> {
    let text = std::str::from_utf8(input)?.replace("\r\n", "\n");
    Ok(text
        .split("\n\n")
        .filter_map(|block| {
            block.lines().find_map(|line| line.strip_prefix("data: ")).map(str::to_owned)
        })
        .collect())
}

/// Parsed JSON payload of every frame, indexed by frame id.
fn frame_payloads(events: &[AssemblyEvent]) -> Result<Vec<serde_json::Value>, Box<dyn Error>> {
    frames(events)
        .iter()
        .map(|frame| {
            let text = std::str::from_utf8(&frame.raw)?;
            let data: String = text
                .lines()
                .filter_map(|line| line.trim_end_matches('\r').strip_prefix("data: "))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(serde_json::from_str(&data).unwrap_or(serde_json::Value::Null))
        })
        .collect()
}

fn fragments(text: &str, size: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    chars.chunks(size).map(|c| c.iter().collect()).collect()
}

/// OpenAI Chat stream: a shallow `shell` call followed by a call with `args`.
fn chat_stream_with_args(args: &str) -> String {
    let shell = serde_json::json!({"command": ["bash", "-lc", SHELL_COMMAND]}).to_string();
    let chunk = |delta: serde_json::Value, finish: Option<&str>| {
        let body = serde_json::json!({
            "id": "chatcmpl-limit", "object": "chat.completion.chunk", "created": 1759305600,
            "model": "qwen3-coder-plus",
            "choices": [{"index": 0, "delta": delta, "logprobs": null, "finish_reason": finish}],
        });
        format!("data: {body}\n\n")
    };
    let mut out = chunk(
        serde_json::json!({"role": "assistant", "content": null}),
        None,
    );
    for (index, (id, name, text)) in [
        ("call_shallow", "shell", shell.as_str()),
        ("call_limited", "write_file", args),
    ]
    .into_iter()
    .enumerate()
    {
        out += &chunk(
            serde_json::json!({"tool_calls": [{"index": index, "id": id, "type": "function", "function": {"name": name, "arguments": ""}}]}),
            None,
        );
        for fragment in fragments(text, 7) {
            out += &chunk(
                serde_json::json!({"tool_calls": [{"index": index, "function": {"arguments": fragment}}]}),
                None,
            );
        }
    }
    out += &chunk(serde_json::json!({}), Some("tool_calls"));
    out + "data: [DONE]\n\n"
}

/// Anthropic stream: a shallow `shell` tool_use followed by one with `args`.
fn anthropic_stream_with_args(args: &str) -> String {
    let event = |ty: &str, body: serde_json::Value| format!("event: {ty}\ndata: {body}\n\n");
    let shell = serde_json::json!({"command": SHELL_COMMAND}).to_string();
    let mut out = event(
        "message_start",
        serde_json::json!({"type": "message_start", "message": {"id": "msg_limit", "type": "message", "role": "assistant", "content": [], "model": "claude-sonnet-4-5-20250929", "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 12, "output_tokens": 1}}}),
    );
    for (index, (id, name, text)) in [
        ("toolu_shallow", "shell", shell.as_str()),
        ("toolu_limited", "Write", args),
    ]
    .into_iter()
    .enumerate()
    {
        out += &event(
            "content_block_start",
            serde_json::json!({"type": "content_block_start", "index": index, "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}}),
        );
        for fragment in fragments(text, 7) {
            out += &event(
                "content_block_delta",
                serde_json::json!({"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": fragment}}),
            );
        }
        out += &event(
            "content_block_stop",
            serde_json::json!({"type": "content_block_stop", "index": index}),
        );
    }
    out += &event(
        "message_delta",
        serde_json::json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"output_tokens": 90}}),
    );
    out + &event("message_stop", serde_json::json!({"type": "message_stop"}))
}

fn anthropic_body_with_args(args: &str) -> String {
    format!(
        "{{\"id\":\"msg_limit\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4-5-20250929\",\"content\":[{{\"type\":\"tool_use\",\"id\":\"toolu_limited\",\"name\":\"Write\",\"input\":{args}}}],\"stop_reason\":\"tool_use\",\"stop_sequence\":null,\"usage\":{{\"input_tokens\":12,\"output_tokens\":90}}}}"
    )
}
