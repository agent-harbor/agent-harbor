// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Active Proxy M2c verification: the HTTP/2 and WebSocket frame sources and
//! sinks.
//!
//! * HTTP/2 (RFC 9113): `END_STREAM` and trailers end the body, an upstream
//!   `RST_STREAM` cancels the response, frames after the end are typed
//!   errors, and the sink re-chunks released frames into zero-copy DATA
//!   frames no longer than the peer's `SETTINGS_MAX_FRAME_SIZE` and ends the
//!   stream only after the last withheld frame. Every stream here went
//!   through the real `h2` 0.4 codec (`tests/support/h2_wire.rs`).
//! * WebSocket (RFC 6455): one provider event per text or binary message,
//!   ping and pong as control frames, a response ending at its terminal
//!   event or a close message, several responses per connection, typed
//!   limit and transport-mismatch failures, and exact message round trips.
//!   Every message went through tungstenite 0.24 (`tests/support/ws_wire.rs`).
//! * Re-encoding: a committed correction is carried over HTTP/2 as exactly
//!   the bytes it is over HTTP/1.1, and over WebSocket as exactly the
//!   corrected SSE `data` payloads, one message each; re-parsing either
//!   yields the committed items.

use std::error::Error;
use std::fs::File;
use std::future::Future;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::pin::pin;
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_active_proxy::websocket::{message_of, message_payload};
use ah_active_proxy::{
    AbortCause, AssemblyEvent, AssemblyLimits, CorrectionPlugin, DecisionPipeline, DigestKey,
    Disposition, EvaluationRequest, FrameCarrier, FrameKind, FrameRecord, Http2End, Http2Frame,
    Http2ResponseSink, Http2ResponseSource, Http2StreamError, ItemAssembler, ItemBody,
    ItemFailureKind, ItemSelection, LifecycleKind, LimitKind, LogicalItem, MessageKind,
    PipelineMode, PipelineStage, PluginFuture, Proposal, ReleasedFrame, Replacement,
    ResponseRewriter, RuleRevision, StageDecision, StreamFailureKind, ToolInput, Transport,
    WireFormat,
};
use ah_domain_types::active_proxy::FallbackPolicy;
use bytes::Bytes;
use tungstenite::Message;
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;

#[path = "support/h2_wire.rs"]
mod h2_wire;
#[path = "support/ws_wire.rs"]
mod ws_wire;

use h2_wire::Wire;

type TestResult = Result<(), Box<dyn Error>>;

// ----------------------------------------------------------------- fixtures

#[derive(Clone)]
struct Body {
    name: &'static str,
    format: WireFormat,
    transport: Transport,
    input: Vec<u8>,
}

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

macro_rules! body {
    ($name:literal, $format:ident, $transport:ident) => {
        Body {
            name: $name,
            format: WireFormat::$format,
            transport: Transport::$transport,
            input: include_bytes!(concat!("fixtures/", $name)).to_vec(),
        }
    };
}

fn corpus() -> Vec<Body> {
    let mut gemini = body!(
        "gemini_generate_content_tools.sse",
        GeminiGenerateContent,
        Sse
    );
    gemini.input = crlf(&gemini.input);
    vec![
        body!("openai_chat_tools.sse", OpenAiChatCompletions, Sse),
        body!("openai_chat_tools.json", OpenAiChatCompletions, Json),
        body!("openai_chat_interleaved.sse", OpenAiChatCompletions, Sse),
        body!("openai_responses_tools.sse", OpenAiResponses, Sse),
        body!("openai_responses_tools.json", OpenAiResponses, Json),
        body!("openai_responses_interleaved.sse", OpenAiResponses, Sse),
        body!("anthropic_messages_tools.sse", AnthropicMessages, Sse),
        body!("anthropic_messages_tools.json", AnthropicMessages, Json),
        gemini,
        body!(
            "gemini_generate_content_tools.json",
            GeminiGenerateContent,
            Json
        ),
    ]
}

/// The `data` payload of every SSE event of a body.
fn sse_payloads(input: &[u8]) -> Vec<String> {
    String::from_utf8(input.to_vec())
        .expect("UTF-8 body")
        .split("\n\n")
        .filter_map(|block| block.lines().find_map(|line| line.strip_prefix("data: ")))
        .map(str::to_owned)
        .collect()
}

fn assembler(body: &Body, transport: Transport, limits: AssemblyLimits) -> ItemAssembler {
    ItemAssembler::new(body.format, transport, limits, ItemSelection::ALL)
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

fn failures(events: &[AssemblyEvent]) -> Vec<ItemFailureKind> {
    events
        .iter()
        .filter_map(|event| match event {
            AssemblyEvent::ItemFailed(failure) => Some(failure.kind.clone()),
            _ => None,
        })
        .collect()
}

fn trailers() -> http::HeaderMap {
    let mut trailers = http::HeaderMap::new();
    trailers.insert(
        "x-upstream-duration-ms",
        http::HeaderValue::from_static("812"),
    );
    trailers
}

/// The body as DATA frames of at most `size` bytes.
fn data_frames(input: &[u8], size: usize) -> Vec<Wire> {
    input
        .chunks(size)
        .map(|chunk| Wire::Data(Bytes::copy_from_slice(chunk)))
        .collect()
}

fn received_data(received: &[Wire]) -> Vec<u8> {
    received
        .iter()
        .flat_map(|wire| match wire {
            Wire::Data(data) => data.to_vec(),
            _ => Vec::new(),
        })
        .collect()
}

/// The sink's frames as stream events for an `h2` server.
fn wire_of(frames: &[Http2Frame]) -> Vec<Wire> {
    frames
        .iter()
        .filter_map(|frame| match frame {
            Http2Frame::Data { payload, .. } if payload.is_empty() => None,
            Http2Frame::Data { payload, .. } => Some(Wire::Data(payload.clone())),
            Http2Frame::Trailers(trailers) => Some(Wire::Trailers(trailers.clone())),
            Http2Frame::Reset(reason) => Some(Wire::Reset(*reason)),
        })
        .collect()
}

// ------------------------------------------------------------- correction

const KEY: [u8; 32] = [0x5a; 32];

/// Corrects every item: JSON arguments gain a leading member, free-form
/// input and text a tagged suffix with characters that need escaping.
struct Corrector;

impl CorrectionPlugin for Corrector {
    fn evaluate(&self, request: EvaluationRequest) -> PluginFuture<'_> {
        let replacement = match &*request.candidate.body {
            ItemBody::ToolCall(call) => match &call.input {
                ToolInput::Json(arguments) => {
                    let inner = arguments.text().trim().strip_prefix('{').unwrap_or("}");
                    let member = "\"ah_note\":\"say \\\"hi\\\"\\n✓\"";
                    Replacement::ToolArguments {
                        text: if inner.trim() == "}" {
                            format!("{{{member}}}")
                        } else {
                            format!("{{{member},{inner}")
                        },
                    }
                }
                ToolInput::Freeform { text } => Replacement::ToolFreeform {
                    text: format!("{text}*** note \"✓\"\n"),
                },
            },
            ItemBody::Text(item) => Replacement::Text {
                text: format!("{} [note \"✓\"]", item.text),
            },
        };
        let decision = StageDecision::Proposal(Proposal {
            rule: RuleRevision::new("note", "rev-1"),
            input_revision: request.candidate.revision,
            precondition_digest: request.candidate.digest,
            replacement,
        });
        Box::pin(async move { decision })
    }
}

fn correcting() -> DecisionPipeline {
    DecisionPipeline::new(
        "transport-test-rev",
        PipelineMode::Correct,
        FallbackPolicy::Passthrough,
        DigestKey::new(KEY),
        AssemblyLimits::default(),
        vec![PipelineStage {
            plugin: Arc::new(Corrector),
            rules: vec![RuleRevision::new("note", "rev-1")],
            failure_policy: FallbackPolicy::Passthrough,
        }],
    )
}

struct ThreadWaker(std::thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        std::thread::park();
    }
}

/// Admit `events`, correcting every completed item at once and releasing
/// failed items unmodified; returns the released frames and the committed
/// items.
fn correct(
    rewriter: &mut ResponseRewriter,
    pipeline: &DecisionPipeline,
    events: Vec<AssemblyEvent>,
    committed: &mut Vec<Arc<LogicalItem>>,
) -> Vec<ReleasedFrame> {
    let mut released = Vec::new();
    for event in events {
        match event {
            AssemblyEvent::Frame(frame) => released.extend(rewriter.admit(frame)),
            AssemblyEvent::ItemCompleted(item) => {
                let (decision, out) = rewriter.settle(block_on(pipeline.evaluate(item)));
                assert_eq!(decision.disposition, Disposition::Corrected);
                if let Some(correction) = decision.correction {
                    committed.push(correction.corrected().clone());
                }
                released.extend(out);
            }
            AssemblyEvent::ItemFailed(failure) => {
                released.extend(rewriter.release_unmodified(failure.item));
            }
            _ => {}
        }
    }
    released
}

// ------------------------------------------------------------------ logging

const DEADLINE: Duration = Duration::from_secs(240);

fn run_logged(test_name: &str, test: impl FnOnce(&mut File) -> TestResult + Send + 'static) {
    let (log, path) = unique_log(test_name).expect("create unique test log");
    let mut worker_log = log.try_clone().expect("share the test log");
    let (done, outcome) = mpsc::channel();
    std::thread::spawn(move || {
        let result = catch_unwind(AssertUnwindSafe(|| test(&mut worker_log)));
        let _ = done.send(match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(error.to_string()),
            Err(payload) => Err(payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "test panicked".to_owned())),
        });
    });
    let message = match outcome.recv_timeout(DEADLINE) {
        Ok(Ok(())) => return,
        Ok(Err(message)) => message,
        Err(_) => format!("did not finish within {DEADLINE:?}"),
    };
    fail_with_log(log, &path, &message);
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

/// `END_STREAM`, trailers and an upstream `RST_STREAM` received through a
/// real `h2` client end the body as RFC 9113 prescribes, frames after the
/// end are typed errors (except the `NO_ERROR` reset a server may send
/// after a complete response), and an upstream reset reaches the
/// downstream client after exactly the bytes released before it.
#[test]
fn http2_source_follows_stream_framing() {
    run_logged("http2_source_follows_stream_framing", |log| {
        let body = body!("openai_responses_tools.sse", OpenAiResponses, Sse);
        let now = Instant::now();
        let limits = AssemblyLimits::default();
        let reference = {
            let mut whole = assembler(&body, Transport::Sse, limits);
            let mut events = whole.push(&body.input, now);
            events.extend(whole.finish(now));
            events
        };
        // The first frame that leaves a tool call open.
        let open_at = frames(&reference)
            .iter()
            .find(|f| {
                f.carries.iter().any(|c| {
                    completed(&reference)
                        .iter()
                        .any(|i| i.item_ref == c.item && i.tool_call().is_some())
                })
            })
            .map(|f| f.span.end as usize)
            .ok_or("no tool frame")?;
        let prefix = &body.input[..open_at + 3];

        // END_STREAM in the middle of an item: the item is truncated.
        let received = h2_wire::transfer(&data_frames(prefix, 97));
        let mut source = Http2ResponseSource::new(assembler(&body, Transport::Sse, limits));
        let events = h2_wire::feed(&mut source, &received, now);
        if source.end() != Some(&Http2End::EndStream)
            || !source.assembler().is_finished()
            || !failures(&events).iter().any(|f| matches!(f, ItemFailureKind::Truncated { .. }))
        {
            return Err(format!("END_STREAM mid-item: {:?}", failures(&events)).into());
        }
        // A frame after the end is a typed error and changes nothing.
        let after = source.data(b"data: {}\n\n", false, now);
        let trailers_after = source.trailers(trailers(), now);
        let expected = |frame| Http2StreamError::FrameAfterEnd {
            frame,
            end: Http2End::EndStream,
        };
        if after != Err(expected("DATA")) || trailers_after != Err(expected("HEADERS")) {
            return Err(format!("frames after END_STREAM: {after:?} {trailers_after:?}").into());
        }
        // RFC 9113 §8.1: a NO_ERROR reset after a complete response.
        if source.reset(0) != Ok(Vec::new()) || source.end() != Some(&Http2End::EndStream) {
            return Err("a reset after END_STREAM changed the response".into());
        }

        // Trailers end a complete body.
        let mut sent = data_frames(&body.input, 1000);
        sent.push(Wire::Trailers(trailers()));
        let received = h2_wire::transfer(&sent);
        let mut source = Http2ResponseSource::new(assembler(&body, Transport::Sse, limits));
        let events = h2_wire::feed(&mut source, &received, now);
        if events != reference || source.end() != Some(&Http2End::Trailers(trailers())) {
            return Err("trailers did not end the body like END_STREAM".into());
        }

        // An upstream RST_STREAM mid-item cancels the response.
        let mut sent = data_frames(prefix, 211);
        sent.push(Wire::Reset(8));
        let received = h2_wire::transfer(&sent);
        if received.last() != Some(&Wire::Reset(8)) || received_data(&received) != prefix {
            return Err(format!("the h2 client did not see the reset: {received:?}").into());
        }
        let mut source = Http2ResponseSource::new(assembler(&body, Transport::Sse, limits));
        let mut rewriter = ResponseRewriter::new();
        let mut released = Vec::new();
        for wire in &received {
            let events = match wire {
                Wire::Data(data) => source.data(data, false, now)?,
                Wire::Reset(reason) => source.reset(*reason)?,
                Wire::Trailers(_) => return Err("unexpected trailers".into()),
            };
            for event in events {
                match event {
                    AssemblyEvent::Frame(frame) => released.extend(rewriter.admit(frame)),
                    AssemblyEvent::ItemFailed(failure) => {
                        if failure.kind
                            != (ItemFailureKind::Cancelled {
                                cause: AbortCause::UpstreamCancelled,
                            })
                        {
                            return Err(
                                format!("reset failed an item as {:?}", failure.kind).into()
                            );
                        }
                        released.extend(rewriter.release_unmodified(failure.item));
                    }
                    AssemblyEvent::ItemCompleted(item) => {
                        released.extend(rewriter.release_unmodified(item.item_ref));
                    }
                    _ => {}
                }
            }
        }
        if source.end() != Some(&Http2End::Reset(8)) || source.reset(8).is_ok() {
            return Err("a second reset was accepted".into());
        }
        let mut sink = Http2ResponseSink::new(Http2ResponseSink::DEFAULT_MAX_FRAME_SIZE);
        let mut out = sink.send(released);
        out.extend(sink.finish(&Http2End::Reset(8), &rewriter).ok_or("reset withheld")?);
        let downstream = h2_wire::transfer(&wire_of(&out));
        if received_data(&downstream) != prefix || downstream.last() != Some(&Wire::Reset(8)) {
            return Err("the downstream client did not receive the prefix and the reset".into());
        }

        // A downstream abort and the buffering limit, through the source.
        let mut source = Http2ResponseSource::new(assembler(&body, Transport::Sse, limits));
        let mut events = source.data(prefix, false, now)?;
        events.extend(source.abort(AbortCause::DownstreamDisconnect));
        if source.end().is_some()
            || !failures(&events).contains(&ItemFailureKind::Cancelled {
                cause: AbortCause::DownstreamDisconnect,
            })
        {
            return Err("a downstream abort through the source".into());
        }
        let short = AssemblyLimits {
            max_buffering: Duration::from_millis(5),
            ..limits
        };
        let mut source = Http2ResponseSource::new(assembler(&body, Transport::Sse, short));
        source.data(prefix, false, now)?;
        let expired = source.poll(now + Duration::from_secs(1));
        if !failures(&expired).iter().any(|f| {
            matches!(f, ItemFailureKind::LimitExceeded(v) if v.limit == LimitKind::BufferingDuration)
        }) {
            return Err(format!("poll did not expire the item: {expired:?}").into());
        }
        writeln!(
            log,
            "END_STREAM, trailers, RST_STREAM, aborts and polls follow RFC 9113"
        )?;
        Ok(())
    });
}

/// The sink cuts released frames into zero-copy DATA frames no longer than
/// the clamped maximum frame size, sends nothing after the end, ends the
/// stream only once nothing is withheld (or at once on a reset), and needs
/// no frame for a disconnected downstream.
#[test]
fn http2_sink_rechunks_without_copying_and_ends_last() {
    run_logged("http2_sink_rechunks_without_copying_and_ends_last", |log| {
        let large: Arc<[u8]> = Arc::from(vec![b'x'; 40_000]);
        let released = |bytes: &Arc<[u8]>| ReleasedFrame {
            id: ah_active_proxy::FrameId(0),
            bytes: bytes.clone(),
            rewritten: false,
            carrier: FrameCarrier::Body,
        };
        for (advertised, sizes) in [
            (0, vec![16_384, 16_384, 7_232]),
            (16_383, vec![16_384, 16_384, 7_232]),
            (20_000, vec![20_000, 20_000]),
            (u32::MAX, vec![40_000]),
        ] {
            let mut sink = Http2ResponseSink::new(advertised);
            let out = sink.send(vec![released(&large)]);
            let mut offset = 0;
            let mut got = Vec::new();
            for frame in &out {
                let Http2Frame::Data {
                    payload,
                    end_stream: false,
                } = frame
                else {
                    return Err(format!("{advertised}: {frame:?}").into());
                };
                if payload.as_ptr() != large[offset..].as_ptr() {
                    return Err(format!("{advertised}: DATA at {offset} was copied").into());
                }
                offset += payload.len();
                got.push(payload.len());
            }
            if got != sizes {
                return Err(format!("{advertised}: DATA sizes {got:?}").into());
            }
        }
        // An empty released frame needs no DATA frame.
        let mut sink = Http2ResponseSink::new(0);
        if !sink.send(vec![released(&Arc::from(Vec::new()))]).is_empty() {
            return Err("an empty frame produced DATA".into());
        }

        // The stream ends only after every withheld frame.
        let body = body!("anthropic_messages_tools.sse", AnthropicMessages, Sse);
        let now = Instant::now();
        let mut whole = assembler(&body, Transport::Sse, AssemblyLimits::default());
        let mut events = whole.push(&body.input, now);
        events.extend(whole.finish(now));
        let mut rewriter = ResponseRewriter::new();
        let mut sink = Http2ResponseSink::new(0);
        let mut items = Vec::new();
        for event in events {
            match event {
                AssemblyEvent::Frame(frame) => {
                    sink.send(rewriter.admit(frame));
                }
                AssemblyEvent::ItemCompleted(item) => items.push(item.item_ref),
                _ => {}
            }
        }
        for end in [Http2End::EndStream, Http2End::Trailers(trailers())] {
            if sink.finish(&end, &rewriter).is_some() || sink.is_ended() {
                return Err("the stream ended before a withheld item".into());
            }
        }
        for item in items {
            sink.send(rewriter.release_unmodified(item));
        }
        let end = sink.finish(&Http2End::Trailers(trailers()), &rewriter);
        if end != Some(vec![Http2Frame::Trailers(trailers())]) || !sink.is_ended() {
            return Err(format!("trailers end: {end:?}").into());
        }
        if !sink.send(vec![released(&large)]).is_empty()
            || sink.finish(&Http2End::EndStream, &rewriter) != Some(Vec::new())
        {
            return Err("the sink sent after the end".into());
        }
        // END_STREAM is an empty DATA frame; a reset ends at once even with
        // frames withheld; a disconnected downstream needs nothing.
        let mut sink = Http2ResponseSink::new(0);
        if sink.finish(&Http2End::EndStream, &ResponseRewriter::new())
            != Some(vec![Http2Frame::Data {
                payload: Bytes::new(),
                end_stream: true,
            }])
        {
            return Err("END_STREAM is not an empty DATA frame".into());
        }
        let mut held = ResponseRewriter::new();
        let mut first = assembler(&body, Transport::Sse, AssemblyLimits::default());
        for event in first.push(&body.input, now) {
            if let AssemblyEvent::Frame(frame) = event {
                held.admit(frame);
            }
        }
        if held.held_frames() == 0 {
            return Err("nothing withheld".into());
        }
        let mut sink = Http2ResponseSink::new(0);
        if sink.finish(&Http2End::Reset(2), &held) != Some(vec![Http2Frame::Reset(2)]) {
            return Err("a reset waited for withheld frames".into());
        }
        held.disconnect();
        let mut sink = Http2ResponseSink::new(0);
        if sink.finish(&Http2End::EndStream, &held) != Some(Vec::new()) || !sink.is_ended() {
            return Err("a disconnected downstream got frames".into());
        }
        writeln!(log, "re-chunking, deferred end, reset and disconnect hold")?;
        Ok(())
    });
}

fn text(json: &str) -> Message {
    Message::text(json.to_owned())
}

/// Several responses on one WebSocket connection: each ends at its own
/// terminal event (`response.completed`, `response.incomplete`,
/// `response.failed`, `error`) or at a close message, which truncates an
/// open item; pings and pongs are control frames that carry nothing;
/// later messages pass through as bypass frames of the same kind; limits
/// and transport mismatches fail typed and lose nothing; and every message
/// kind round-trips exactly.
#[test]
fn websocket_source_segments_responses_and_control_messages() {
    run_logged(
        "websocket_source_segments_responses_and_control_messages",
        |log| {
            let body = body!("openai_responses_tools.sse", OpenAiResponses, Sse);
            let now = Instant::now();
            let limits = AssemblyLimits::default();
            let events: Vec<Message> = sse_payloads(&body.input).iter().map(|p| text(p)).collect();
            // Each terminal event ends its response.
            for terminal in [
                r#"{"type":"response.completed","sequence_number":9,"response":{"id":"r","status":"completed","output":[]}}"#,
                r#"{"type":"response.incomplete","sequence_number":9,"response":{"id":"r","status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[]}}"#,
                r#"{"type":"response.failed","sequence_number":9,"response":{"id":"r","status":"failed","error":{"message":"boom"},"output":[]}}"#,
                r#"{"type":"error","sequence_number":9,"message":"rate limited"}"#,
            ] {
                let mut ws = assembler(&body, Transport::WebSocket, limits);
                let mut got = Vec::new();
                for message in [
                    text(
                        r#"{"type":"response.created","sequence_number":0,"response":{"id":"r","status":"in_progress"}}"#,
                    ),
                    Message::Ping(b"keepalive".to_vec()),
                    text(terminal),
                ] {
                    if ws.is_finished() {
                        return Err(format!("finished before {message:?}").into());
                    }
                    got.extend(ws.push_websocket(&message, now).ok_or("a message")?);
                }
                let control = frames(&got).iter().filter(|f| f.kind == FrameKind::Control).count();
                if !ws.is_finished() || control != 1 {
                    return Err(format!(
                        "{terminal}: finished {} control {control}",
                        ws.is_finished()
                    )
                    .into());
                }
                // A later message belongs to no response of this assembler.
                let later = ws.push_message(MessageKind::Binary, b"\x00\x01", now);
                let later = frames(&later);
                if later.len() != 1
                    || later[0].kind != FrameKind::Bypass
                    || later[0].carrier != FrameCarrier::Message(MessageKind::Binary)
                {
                    return Err(format!("{terminal}: message after the end {later:?}").into());
                }
            }

            // A close message in the middle of a tool call truncates it.
            let open = events
                .iter()
                .position(|m| {
                    m.to_text().is_ok_and(|t| t.contains("function_call_arguments.delta"))
                })
                .ok_or("no argument delta")?;
            let mut ws = assembler(&body, Transport::WebSocket, limits);
            let mut got = Vec::new();
            for message in &events[..=open] {
                got.extend(ws.push_websocket(message, now).ok_or("a message")?);
            }
            let close = Message::Close(Some(CloseFrame {
                code: CloseCode::Away,
                reason: "server restart".into(),
            }));
            got.extend(ws.push_websocket(&close, now).ok_or("a message")?);
            let last = frames(&got).last().copied().ok_or("no frame")?.clone();
            if !ws.is_finished()
                || last.kind != FrameKind::Control
                || !last.carries.is_empty()
                || !failures(&got).iter().any(|f| matches!(f, ItemFailureKind::Truncated { .. }))
            {
                return Err(format!("close mid-item: {:?}", failures(&got)).into());
            }
            // Released as the proxy would: completed items at once, the
            // failed one under pass-through. Before the close, every frame
            // ahead of the open tool call has already streamed, and nothing
            // of the tool call or after it.
            let mut rewriter = ResponseRewriter::new();
            let mut sent = Vec::new();
            let mut before_close = None;
            for event in got.iter().cloned() {
                match event {
                    AssemblyEvent::Frame(frame) => {
                        if frame.kind == FrameKind::Control {
                            before_close = Some(sent.len());
                        }
                        sent.extend(rewriter.admit(frame));
                    }
                    AssemblyEvent::ItemFailed(failure) => {
                        sent.extend(rewriter.release_unmodified(failure.item));
                    }
                    AssemblyEvent::ItemCompleted(item) => {
                        sent.extend(rewriter.release_unmodified(item.item_ref));
                    }
                    _ => {}
                }
            }
            let truncated = got
                .iter()
                .find_map(|e| match e {
                    AssemblyEvent::ItemFailed(f) => Some(f.item),
                    _ => None,
                })
                .ok_or("no failed item")?;
            let first_open = frames(&got)
                .iter()
                .position(|f| f.carries.iter().any(|c| c.item == truncated))
                .ok_or("the open item has no frame")?;
            if before_close != Some(first_open) {
                return Err(format!(
                    "{before_close:?} frames streamed before the close, expected {first_open}"
                )
                .into());
            }
            let messages: Vec<Message> =
                sent.iter().filter_map(ReleasedFrame::to_message).collect();
            let mut expected: Vec<Message> = events[..=open].to_vec();
            expected.push(close);
            if messages != expected {
                return Err("the close or a message did not round-trip".into());
            }

            // A message over the frame limit fails the stream into bypass;
            // the oversized and every later message pass through intact.
            let small = AssemblyLimits {
                max_frame_bytes: 64,
                ..limits
            };
            let mut ws = assembler(&body, Transport::WebSocket, small);
            let mut got =
                ws.push_message(MessageKind::Text, br#"{"type":"response.created"}"#, now);
            // Exactly at the limit: still decoded.
            let mut at_limit = br#"{"type":"response.x_future","pad":""}"#.to_vec();
            let pad = 64 - at_limit.len();
            at_limit.splice(
                at_limit.len() - 2..at_limit.len() - 2,
                std::iter::repeat_n(b'x', pad),
            );
            got.extend(ws.push_message(MessageKind::Text, &at_limit, now));
            got.extend(ws.push_message(MessageKind::Text, &[b' '; 65], now));
            got.extend(ws.push_message(MessageKind::Ping, b"", now));
            let bypass: Vec<_> = frames(&got)
                .iter()
                .filter(|f| f.kind == FrameKind::Bypass)
                .map(|f| (f.carrier, f.raw.len(), f.span.start))
                .collect();
            let failed = got.iter().find_map(|e| match e {
                AssemblyEvent::StreamFailed(failure) => Some(failure.clone()),
                _ => None,
            });
            let decoded = frames(&got).iter().filter(|f| f.kind != FrameKind::Bypass).count();
            let before = br#"{"type":"response.created"}"#.len() as u64 + 64;
            if decoded != 2
                || bypass
                    != [
                        (FrameCarrier::Message(MessageKind::Text), 65, before),
                        (FrameCarrier::Message(MessageKind::Ping), 0, before + 65),
                    ]
                || !failed.as_ref().is_some_and(|f| {
                    f.offset == before + 64
                        && matches!(f.kind, StreamFailureKind::LimitExceeded(v)
                            if v.limit == LimitKind::FrameBytes && v.maximum == 64 && v.observed == 65)
                })
            {
                return Err(format!("frame limit: {decoded} decoded, {bypass:?}, {failed:?}").into());
            }

            // Transport mismatches, both ways, lose nothing.
            let mut ws = assembler(&body, Transport::WebSocket, limits);
            let got = ws.push(b"data: {}\n\n", now);
            let mismatch = |got: &[AssemblyEvent], expected, received| {
                got.iter().any(|e| {
                    matches!(e, AssemblyEvent::StreamFailed(f)
                        if f.kind == StreamFailureKind::TransportMismatch { expected, received })
                })
            };
            if !mismatch(&got, Transport::WebSocket, Transport::Sse)
                || frames(&got).iter().map(|f| (f.kind.clone(), f.carrier)).collect::<Vec<_>>()
                    != [(FrameKind::Bypass, FrameCarrier::Body)]
            {
                return Err(format!("bytes into a WebSocket assembler: {got:?}").into());
            }
            for (transport, partial) in [
                (Transport::Sse, &b"data: {\"type\":"[..]),
                (Transport::Json, b"{\"id\":"),
            ] {
                let mut http = assembler(&body, transport, limits);
                let mut got = http.push(partial, now);
                got.extend(http.push_message(MessageKind::Text, b"{}", now));
                got.extend(http.finish(now));
                let shape: Vec<_> = frames(&got)
                    .iter()
                    .map(|f| (f.kind.clone(), f.carrier, f.raw.to_vec()))
                    .collect();
                if !mismatch(&got, transport, Transport::WebSocket)
                    || shape
                        != [
                            (FrameKind::Bypass, FrameCarrier::Body, partial.to_vec()),
                            (
                                FrameKind::Bypass,
                                FrameCarrier::Message(MessageKind::Text),
                                b"{}".to_vec(),
                            ),
                        ]
                {
                    return Err(
                        format!("a message into a {transport:?} assembler: {shape:?}").into(),
                    );
                }
            }
            if ws
                .push_websocket(
                    &Message::Frame(tungstenite::protocol::frame::Frame::ping(Vec::new())),
                    now,
                )
                .is_some()
            {
                return Err("a raw frame was accepted as a message".into());
            }

            // Every message kind round-trips exactly.
            for message in [
                text("{\"type\":\"x\"}"),
                Message::Binary(vec![0, 159, 146, 150]),
                Message::Ping(b"p".to_vec()),
                Message::Pong(Vec::new()),
                Message::Close(None),
                Message::Close(Some(CloseFrame {
                    code: CloseCode::Normal,
                    reason: "done ✓".into(),
                })),
            ] {
                let (kind, payload) = message_payload(&message).ok_or("a message")?;
                if message_of(kind, &payload) != message {
                    return Err(format!("{message:?} did not round-trip").into());
                }
            }
            if message_of(MessageKind::Text, &[0xff, 0xfe]) != Message::Binary(vec![0xff, 0xfe])
                || message_of(MessageKind::Close, &[3]) != Message::Close(None)
            {
                return Err("invalid payloads were altered".into());
            }
            let body_frame = ReleasedFrame {
                id: ah_active_proxy::FrameId(0),
                bytes: Arc::from(&b"data: {}\n\n"[..]),
                rewritten: false,
                carrier: FrameCarrier::Body,
            };
            if body_frame.to_message().is_some() {
                return Err("a body frame became a message".into());
            }
            // The lifecycle of each response is reported.
            let mut ws = assembler(&body, Transport::WebSocket, limits);
            let lifecycle: Vec<LifecycleKind> = events
                .iter()
                .flat_map(|m| ws.push_websocket(m, now).unwrap_or_default())
                .filter_map(|e| match e {
                    AssemblyEvent::Lifecycle(l) => Some(l.kind),
                    _ => None,
                })
                .collect();
            if lifecycle.first() != Some(&LifecycleKind::ResponseStarted)
                || lifecycle.last() != Some(&LifecycleKind::ResponseCompleted)
            {
                return Err(format!("lifecycle {lifecycle:?}").into());
            }
            writeln!(
                log,
                "terminal events, close, control, limits, mismatches and round trips hold"
            )?;
            Ok(())
        },
    );
}

/// A committed correction over HTTP/2 reaches the downstream client as
/// exactly the bytes it is over HTTP/1.1, re-chunked into DATA frames, and
/// re-parses (through a second real `h2` hop) to the committed items; over
/// WebSocket each corrected event is one message of the provider's kind
/// whose payload is exactly the corrected SSE `data`, and the messages
/// re-parse to the committed items.
#[test]
fn corrected_items_reencode_over_http2_and_websocket() {
    run_logged("corrected_items_reencode_over_http2_and_websocket", |log| {
        let pipeline = correcting();
        let now = Instant::now();
        let limits = AssemblyLimits::default();
        for body in corpus() {
            // HTTP/1.1 reference.
            let mut http1 = assembler(&body, body.transport, limits);
            let mut events = http1.push(&body.input, now);
            events.extend(http1.finish(now));
            let mut committed = Vec::new();
            let mut rewriter = ResponseRewriter::new();
            let reference: Vec<u8> = correct(&mut rewriter, &pipeline, events, &mut committed)
                .iter()
                .flat_map(|f| f.bytes.iter().copied())
                .collect();
            if committed.is_empty() || reference == body.input {
                return Err(format!("{}: nothing corrected", body.name).into());
            }
            // HTTP/2 on both sides.
            let received = h2_wire::transfer(&data_frames(&body.input, 173));
            let mut source = Http2ResponseSource::new(assembler(&body, body.transport, limits));
            let mut rewriter = ResponseRewriter::new();
            let mut over_h2 = Vec::new();
            let released = correct(
                &mut rewriter,
                &pipeline,
                h2_wire::feed(&mut source, &received, now),
                &mut over_h2,
            );
            let mut sink = Http2ResponseSink::new(0);
            let mut sent = sink.send(released);
            sent.extend(sink.finish(&Http2End::EndStream, &rewriter).ok_or("withheld")?);
            let downstream = h2_wire::transfer(&wire_of(&sent));
            if received_data(&downstream) != reference || over_h2 != committed {
                return Err(format!("{}: HTTP/2 output differs from HTTP/1.1", body.name).into());
            }
            let mut again = Http2ResponseSource::new(assembler(&body, body.transport, limits));
            let reparsed = h2_wire::feed(&mut again, &downstream, now);
            let items: Vec<ItemBody> =
                completed(&reparsed).iter().map(|i| i.body.clone()).collect();
            let expected: Vec<ItemBody> = committed.iter().map(|i| i.body.clone()).collect();
            if !failures(&reparsed).is_empty() || items != expected {
                return Err(format!("{}: HTTP/2 output re-parses to {items:?}", body.name).into());
            }
            // WebSocket: OpenAI Responses streams only.
            if body.format != WireFormat::OpenAiResponses || body.transport != Transport::Sse {
                writeln!(log, "{}: HTTP/2 re-encoding identical", body.name)?;
                continue;
            }
            let messages: Vec<Message> =
                sse_payloads(&body.input).iter().map(|p| text(p)).collect();
            let wire = ws_wire::encode(
                &messages,
                &mut |_, length| vec![length / 3, length / 2],
                true,
            );
            let upstream: Vec<Message> = ws_wire::decode(&wire, &[1, 7, 4000])
                .into_iter()
                .filter(|m| !m.is_ping())
                .collect();
            let mut ws = assembler(&body, Transport::WebSocket, limits);
            let events: Vec<AssemblyEvent> = upstream
                .iter()
                .flat_map(|m| ws.push_websocket(m, now).unwrap_or_default())
                .collect();
            let mut rewriter = ResponseRewriter::new();
            let mut over_ws = Vec::new();
            let sent: Vec<Message> = correct(&mut rewriter, &pipeline, events, &mut over_ws)
                .iter()
                .filter_map(ReleasedFrame::to_message)
                .collect();
            let downstream =
                ws_wire::decode(&ws_wire::encode(&sent, &mut |_, _| Vec::new(), false), &[]);
            let corrected_sse = sse_payloads(&reference);
            let payloads: Vec<String> = downstream
                .iter()
                // Box the error at the closure: `tungstenite::Error` is 136+ bytes,
                // which clippy's `result_large_err` refuses on the closure's return.
                .map(|m| m.to_text().map(str::to_owned).map_err(Box::<dyn Error>::from))
                .collect::<Result<_, _>>()?;
            if payloads != corrected_sse || downstream.len() != messages.len() {
                return Err(format!(
                    "{}: WebSocket payloads differ from corrected SSE",
                    body.name
                )
                .into());
            }
            let items: Vec<ItemBody> = over_ws.iter().map(|i| i.body.clone()).collect();
            if items != expected {
                return Err(format!("{}: WebSocket corrections differ", body.name).into());
            }
            let mut again = assembler(&body, Transport::WebSocket, limits);
            let reparsed: Vec<AssemblyEvent> = downstream
                .iter()
                .flat_map(|m| again.push_websocket(m, now).unwrap_or_default())
                .collect();
            let items: Vec<ItemBody> =
                completed(&reparsed).iter().map(|i| i.body.clone()).collect();
            if !failures(&reparsed).is_empty() || items != expected || !again.is_finished() {
                return Err(
                    format!("{}: WebSocket output re-parses to {items:?}", body.name).into(),
                );
            }
            writeln!(
                log,
                "{}: HTTP/2 and WebSocket re-encoding identical",
                body.name
            )?;
        }
        Ok(())
    });
}
