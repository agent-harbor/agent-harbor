// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Active Proxy M2c independent review: adversarial transport and
//! cancellation cases the author's suites do not reach.
//!
//! * A WebSocket response that ends at `response.failed` or `error` in the
//!   middle of a tool call, on a connection that carries a Codex warmup
//!   response before it and a complete response after it, with every data
//!   message fragmented into continuation frames and pings interleaved,
//!   all read through tungstenite 0.24.
//! * An upstream `RST_STREAM` while an item is still being corrected (a
//!   first stage already proposed a private candidate, the second never
//!   answers), through a real `h2` client upstream and a real `h2` client
//!   downstream, under `correct`, `enforce` and `observe`.
//! * An upstream cancellation followed by a downstream disconnect (and the
//!   reverse order of consequences: a blocked item, then a disconnect).
//! * `SETTINGS_MAX_FRAME_SIZE` re-chunking at the exact frame-size
//!   boundaries.
//! * A WebSocket message larger than the frame limit, assembled by
//!   tungstenite from hundreds of continuation frames with pings in
//!   between, in the middle of an open item.
//! * A WebSocket response whose stream failed (a message over the frame
//!   limit, or a transport mismatch) still ends at its terminal event or a
//!   close message, at exactly the payloads the decoder ends at; a stray
//!   message never ends an SSE or JSON response, and a Responses terminal
//!   event never ends a WebSocket response of another wire format.

use std::error::Error;
use std::fs::File;
use std::future::Future;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_active_proxy::{
    AbortCause, AssemblyEvent, AssemblyLimits, CancelNotice, CancelSignal, CorrectionPlugin,
    DecisionKind, DecisionPipeline, DigestKey, Disposition, EvaluationRequest, FrameCarrier,
    FrameKind, FrameRecord, HostFailure, Http2End, Http2Frame, Http2ResponseSink,
    Http2ResponseSource, ItemAssembler, ItemBody, ItemDecision, ItemFailureKind, ItemSelection,
    LimitKind, LogicalItem, MessageKind, PipelineMode, PipelineOutcome, PipelineStage,
    PluginFuture, Proposal, ReleasedFrame, Replacement, ResponseRewriter, RuleRevision,
    StageDecision, StageResult, StreamFailureKind, ToolInput, Transport, WireFormat,
};
use ah_domain_types::active_proxy::FallbackPolicy;
use bytes::Bytes;
use tungstenite::Message;

#[path = "support/h2_wire.rs"]
mod h2_wire;
#[path = "support/ws_wire.rs"]
mod ws_wire;

use h2_wire::Wire;

type TestResult = Result<(), Box<dyn Error>>;

const RESPONSES_SSE: &[u8] = include_bytes!("fixtures/openai_responses_tools.sse");
const KEY: [u8; 32] = [0x3c; 32];

// ------------------------------------------------------------------ helpers

/// The `data` payload of every SSE event: the same response's WebSocket
/// messages.
fn sse_payloads(input: &[u8]) -> Vec<String> {
    String::from_utf8(input.to_vec())
        .expect("UTF-8 body")
        .split("\n\n")
        .filter_map(|block| block.lines().find_map(|line| line.strip_prefix("data: ")))
        .map(str::to_owned)
        .collect()
}

fn responses_assembler(transport: Transport, limits: AssemblyLimits) -> ItemAssembler {
    ItemAssembler::new(
        WireFormat::OpenAiResponses,
        transport,
        limits,
        ItemSelection::ALL,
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

fn failures(events: &[AssemblyEvent]) -> Vec<ItemFailureKind> {
    events
        .iter()
        .filter_map(|event| match event {
            AssemblyEvent::ItemFailed(failure) => Some(failure.kind.clone()),
            _ => None,
        })
        .collect()
}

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

fn concat(released: &[ReleasedFrame]) -> Vec<u8> {
    released.iter().flat_map(|f| f.bytes.iter().copied()).collect()
}

struct NoopWaker;

impl Wake for NoopWaker {
    fn wake(self: Arc<Self>) {}
}

// ------------------------------------------------------------------ plugins

/// Proposes a leading `ah_review` member (JSON arguments) or a suffix
/// (free-form input and text) at once.
struct Corrector;

impl CorrectionPlugin for Corrector {
    fn evaluate(&self, request: EvaluationRequest) -> PluginFuture<'_> {
        let replacement = match &*request.candidate.body {
            ItemBody::ToolCall(call) => match &call.input {
                ToolInput::Json(arguments) => {
                    let inner = arguments.text().trim().strip_prefix('{').unwrap_or("}");
                    let member = "\"ah_review\":\"\\u2713\"";
                    Replacement::ToolArguments {
                        text: if inner.trim() == "}" {
                            format!("{{{member}}}")
                        } else {
                            format!("{{{member},{inner}")
                        },
                    }
                }
                ToolInput::Freeform { text } => Replacement::ToolFreeform {
                    text: format!("{text}# reviewed\n"),
                },
            },
            ItemBody::Text(item) => Replacement::Text {
                text: format!("{} (reviewed)", item.text),
            },
        };
        let decision = StageDecision::Proposal(Proposal {
            rule: RuleRevision::new("review-a", "rev-1"),
            input_revision: request.candidate.revision,
            precondition_digest: request.candidate.digest,
            replacement,
        });
        Box::pin(async move { decision })
    }
}

/// A stage that never answers: it only ends by cancellation. Counts its
/// live futures and records every `item/cancel` notice.
#[derive(Default)]
struct Hang {
    live: Arc<AtomicIsize>,
    notices: Mutex<Vec<CancelNotice>>,
}

struct HangFuture(Arc<AtomicIsize>);

impl Drop for HangFuture {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Future for HangFuture {
    type Output = StageDecision;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<StageDecision> {
        Poll::Pending
    }
}

impl CorrectionPlugin for Hang {
    fn evaluate(&self, _request: EvaluationRequest) -> PluginFuture<'_> {
        self.live.fetch_add(1, Ordering::SeqCst);
        Box::pin(HangFuture(self.live.clone()))
    }

    fn cancel(&self, notice: &CancelNotice) {
        self.notices.lock().expect("notices").push(notice.clone());
    }
}

fn stage(plugin: Arc<dyn CorrectionPlugin>, rule: &str, policy: FallbackPolicy) -> PipelineStage {
    PipelineStage {
        plugin,
        rules: vec![RuleRevision::new(rule, "rev-1")],
        failure_policy: policy,
    }
}

/// `correct` with pass-through, `enforce` with block, and `observe` with a
/// block policy that observe never applies.
const MODES: [(PipelineMode, FallbackPolicy); 3] = [
    (PipelineMode::Correct, FallbackPolicy::Passthrough),
    (PipelineMode::Enforce, FallbackPolicy::Block),
    (PipelineMode::Observe, FallbackPolicy::Block),
];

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

/// One WebSocket connection carries a Codex warmup response, then a
/// response that ends at `response.failed` or `error` in the middle of a
/// tool call, then a complete response. Every data message is fragmented
/// into continuation frames with a ping after each fragment and read
/// through tungstenite. The proxy starts a new assembler whenever the
/// current one `is_finished()`. The interrupted response truncates exactly
/// the open tool call, its messages (pings included) round-trip exactly
/// under pass-through, and the next response assembles the same items as
/// the same events on a connection of their own.
#[test]
fn websocket_terminal_event_mid_tool_call_ends_only_its_response() {
    run_logged(
        "websocket_terminal_event_mid_tool_call_ends_only_its_response",
        |log| {
            let events: Vec<Message> =
                sse_payloads(RESPONSES_SSE).into_iter().map(Message::text).collect();
            let open = events
                .iter()
                .position(|m| {
                    m.to_text().is_ok_and(|t| t.contains("function_call_arguments.delta"))
                })
                .ok_or("no argument delta")?;
            let limits = AssemblyLimits::default();
            // The complete response alone: the reference items.
            let mut alone = responses_assembler(Transport::WebSocket, limits);
            let now = Instant::now();
            let reference: Vec<AssemblyEvent> = events
                .iter()
                .flat_map(|m| alone.push_websocket(m, now).unwrap_or_default())
                .collect();
            let reference_items: Vec<ItemBody> =
                completed(&reference).iter().map(|i| i.body.clone()).collect();
            if reference_items.is_empty() || !alone.is_finished() {
                return Err("the reference response did not assemble".into());
            }
            for terminal in [
                r#"{"type":"response.failed","sequence_number":14,"response":{"id":"r1","status":"failed","error":{"code":"server_error","message":"boom"},"output":[]}}"#,
                r#"{"type":"error","sequence_number":14,"code":"server_error","message":"boom"}"#,
            ] {
                let mut connection = vec![
                    Message::text(
                        r#"{"type":"response.created","sequence_number":0,"response":{"id":"warm","status":"in_progress"}}"#,
                    ),
                    Message::text(
                        r#"{"type":"response.completed","sequence_number":1,"response":{"id":"warm","status":"completed","output":[]}}"#,
                    ),
                ];
                connection.extend(events[..=open].iter().cloned());
                connection.push(Message::text(terminal));
                connection.extend(events.iter().cloned());
                let wire = ws_wire::encode(
                    &connection,
                    &mut |index, length| vec![length / 4, length / 2 + index % 3],
                    true,
                );
                let cuts: Vec<usize> = (1..wire.len()).step_by(61).collect();
                let received = ws_wire::decode(&wire, &cuts);
                let data: Vec<&Message> = received.iter().filter(|m| !m.is_ping()).collect();
                if data.len() != connection.len()
                    || data.iter().zip(&connection).any(|(a, b)| *a != b)
                {
                    return Err("tungstenite did not reassemble the messages".into());
                }
                // Route as the proxy does: a new assembler after each end.
                let mut responses: Vec<(ItemAssembler, Vec<Message>, Vec<AssemblyEvent>)> =
                    Vec::new();
                for message in &received {
                    if responses.last().is_none_or(|(a, _, _)| a.is_finished()) {
                        responses.push((
                            responses_assembler(Transport::WebSocket, limits),
                            Vec::new(),
                            Vec::new(),
                        ));
                    }
                    let (assembler, inputs, out) = responses.last_mut().ok_or("no response")?;
                    inputs.push(message.clone());
                    out.extend(assembler.push_websocket(message, now).ok_or("a message")?);
                }
                if responses.len() != 3 || responses.iter().any(|(a, _, _)| !a.is_finished()) {
                    return Err(format!("{terminal}: {} responses", responses.len()).into());
                }
                // Warmup: no item.
                let (_, _, warm) = &responses[0];
                if !completed(warm).is_empty() || !failures(warm).is_empty() {
                    return Err("the warmup response produced items".into());
                }
                // The interrupted response: exactly the open call truncated.
                let (_, inputs, interrupted) = &responses[1];
                let truncated: Vec<_> = interrupted
                    .iter()
                    .filter_map(|e| match e {
                        AssemblyEvent::ItemFailed(f) => Some(f.clone()),
                        _ => None,
                    })
                    .collect();
                if truncated.len() != 1
                    || !matches!(
                        truncated[0].kind,
                        ItemFailureKind::Truncated { .. }
                            | ItemFailureKind::ProviderTerminated { .. }
                    )
                    || frames(interrupted)
                        .iter()
                        .any(|f| f.kind == FrameKind::Control && !f.carries.is_empty())
                {
                    return Err(format!("{terminal}: interrupted {truncated:?}").into());
                }
                let mut rewriter = ResponseRewriter::new();
                let mut sent = Vec::new();
                for event in interrupted.iter().cloned() {
                    match event {
                        AssemblyEvent::Frame(frame) => sent.extend(rewriter.admit(frame)),
                        AssemblyEvent::ItemFailed(f) => {
                            sent.extend(rewriter.release_unmodified(f.item));
                        }
                        AssemblyEvent::ItemCompleted(i) => {
                            sent.extend(rewriter.release_unmodified(i.item_ref));
                        }
                        _ => {}
                    }
                }
                let out: Vec<Message> = sent.iter().filter_map(ReleasedFrame::to_message).collect();
                if &out != inputs || rewriter.held_frames() != 0 {
                    return Err(format!("{terminal}: messages did not round-trip").into());
                }
                writeln!(
                    log,
                    "{terminal}: open call failed as {:?}",
                    truncated[0].kind
                )?;
                // The next response is unaffected.
                let (_, _, next) = &responses[2];
                let items: Vec<ItemBody> = completed(next).iter().map(|i| i.body.clone()).collect();
                if items != reference_items || !failures(next).is_empty() {
                    return Err(format!("{terminal}: the next response differs").into());
                }
            }
            writeln!(log, "terminal events end only their own response")?;
            Ok(())
        },
    );
}

/// The provider resets the HTTP/2 stream while items are being corrected:
/// the first stage already proposed a private candidate, the second never
/// answers. Through a real `h2` client on both sides, under `correct`,
/// `enforce` and `observe`, the agent receives only provider bytes —
/// everything under pass-through and observe, everything before the first
/// blocked item under block — and then the reset, even with frames still
/// withheld; each abandoned stage gets exactly one notice; nothing leaks.
#[test]
fn http2_reset_mid_correction_releases_only_provider_bytes_then_the_reset() {
    run_logged(
        "http2_reset_mid_correction_releases_only_provider_bytes_then_the_reset",
        |log| {
            let limits = AssemblyLimits::default();
            let now = Instant::now();
            // Cut 40 bytes into the event after the first tool call
            // completed: one item mid-correction, one item open.
            let mut whole = responses_assembler(Transport::Sse, limits);
            let mut reference = whole.push(RESPONSES_SSE, now);
            reference.extend(whole.finish(now));
            let mut last_end = 0;
            let mut cut = None;
            for event in &reference {
                match event {
                    AssemblyEvent::Frame(frame) => last_end = frame.span.end as usize,
                    AssemblyEvent::ItemCompleted(item) if item.tool_call().is_some() => {
                        cut = Some(last_end + 40);
                        break;
                    }
                    _ => {}
                }
            }
            let cut = cut.ok_or("no tool call")?;
            let prefix = &RESPONSES_SSE[..cut];
            let mut sent = data_frames(prefix, 89);
            sent.push(Wire::Reset(8));
            let received = h2_wire::transfer(&sent);
            if received_data(&received) != prefix || received.last() != Some(&Wire::Reset(8)) {
                return Err("the upstream h2 client did not see the prefix and reset".into());
            }
            for (mode, policy) in MODES {
                let label = format!("{mode:?}/{policy:?}");
                let hang = Arc::new(Hang::default());
                let pipeline = DecisionPipeline::new(
                    "review-rev",
                    mode,
                    policy,
                    DigestKey::new(KEY),
                    limits,
                    vec![
                        stage(Arc::new(Corrector), "review-a", policy),
                        stage(hang.clone(), "review-b", policy),
                    ],
                );
                let blocks = mode != PipelineMode::Observe && policy == FallbackPolicy::Block;
                let signal = CancelSignal::new();
                let mut source =
                    Http2ResponseSource::new(responses_assembler(Transport::Sse, limits));
                let mut rewriter = ResponseRewriter::new();
                let mut admitted: Vec<FrameRecord> = Vec::new();
                let mut released: Vec<ReleasedFrame> = Vec::new();
                let mut pending: Vec<Pin<Box<dyn Future<Output = PipelineOutcome> + '_>>> =
                    Vec::new();
                let mut decisions: Vec<ItemDecision> = Vec::new();
                let mut evaluated = 0;
                let waker = Waker::from(Arc::new(NoopWaker));
                let mut cx = Context::from_waker(&waker);
                for wire in &received {
                    let events = match wire {
                        Wire::Data(data) => source.data(data, false, now)?,
                        Wire::Reset(reason) => {
                            signal.cancel(AbortCause::UpstreamCancelled);
                            source.reset(*reason)?
                        }
                        Wire::Trailers(_) => return Err("unexpected trailers".into()),
                    };
                    for event in events {
                        match event {
                            AssemblyEvent::Frame(frame) => {
                                admitted.push(frame.clone());
                                released.extend(rewriter.admit(frame));
                            }
                            AssemblyEvent::ItemCompleted(item) => {
                                evaluated += 1;
                                pending
                                    .push(Box::pin(pipeline.evaluate_cancellable(item, &signal)));
                            }
                            AssemblyEvent::ItemFailed(failure) => {
                                if failure.kind
                                    != (ItemFailureKind::Cancelled {
                                        cause: AbortCause::UpstreamCancelled,
                                    })
                                {
                                    return Err(format!("{label}: {failure:?}").into());
                                }
                                if !blocks {
                                    released.extend(rewriter.release_unmodified(failure.item));
                                }
                            }
                            _ => {}
                        }
                    }
                    let mut still = Vec::new();
                    for mut evaluation in pending.drain(..) {
                        match evaluation.as_mut().poll(&mut cx) {
                            Poll::Ready(outcome) => {
                                let (decision, out) = rewriter.settle(outcome);
                                decisions.push(decision);
                                released.extend(out);
                            }
                            Poll::Pending => still.push(evaluation),
                        }
                    }
                    pending = still;
                }
                // Every evaluation ended within one poll of the reset.
                if !pending.is_empty()
                    || hang.live.load(Ordering::SeqCst) != 0
                    || signal.watchers() != 0
                {
                    return Err(format!("{label}: an evaluation or registration leaked").into());
                }
                let notices = hang.notices.lock().expect("notices").clone();
                if evaluated == 0
                    || decisions.len() != evaluated
                    || notices.len() != evaluated
                    || notices.iter().any(|n| n.cause != Some(AbortCause::UpstreamCancelled))
                {
                    return Err(format!(
                        "{label}: {evaluated} evaluated, {} decisions, {} notices",
                        decisions.len(),
                        notices.len()
                    )
                    .into());
                }
                for decision in &decisions {
                    let records: Vec<&StageResult> =
                        decision.stages.iter().map(|s| &s.result).collect();
                    let expected = if blocks {
                        Disposition::Blocked
                    } else {
                        Disposition::Original
                    };
                    if decision.disposition != expected
                        || decision.kind != DecisionKind::EngineError
                        || decision.correction.is_some()
                        || decision.host_failure
                            != Some(HostFailure::Cancelled(AbortCause::UpstreamCancelled))
                        || records.len() != 2
                        || !matches!(records[0], StageResult::Applied(_))
                        || !matches!(records[1], StageResult::Cancelled { .. })
                    {
                        return Err(format!("{label}: {decision:#?}").into());
                    }
                }
                // Only provider allocations were released, in order.
                for frame in &released {
                    let raw = admitted
                        .iter()
                        .find(|f| f.id == frame.id)
                        .ok_or("released a frame never admitted")?;
                    if frame.rewritten || !Arc::ptr_eq(&frame.bytes, &raw.raw) {
                        return Err(format!("{label}: {} is not the provider's", frame.id).into());
                    }
                }
                let out = concat(&released);
                if blocks {
                    let first_held = admitted
                        .iter()
                        .find(|f| !released.iter().any(|r| r.id == f.id))
                        .ok_or("nothing withheld")?;
                    if rewriter.held_frames() == 0
                        || out != prefix[..first_held.span.start as usize]
                    {
                        return Err(
                            format!("{label}: released more than the unblocked prefix").into()
                        );
                    }
                } else if out != prefix || rewriter.held_frames() != 0 {
                    return Err(format!("{label}: the agent did not get the provider bytes").into());
                }
                // Downstream: the released bytes, then the reset, through h2.
                let mut sink = Http2ResponseSink::new(Http2ResponseSink::DEFAULT_MAX_FRAME_SIZE);
                let mut frames_out = sink.send(released.clone());
                let end = source.end().cloned().ok_or("no upstream end")?;
                frames_out.extend(sink.finish(&end, &rewriter).ok_or("the reset waited")?);
                let downstream = h2_wire::transfer(&wire_of(&frames_out));
                if received_data(&downstream) != out || downstream.last() != Some(&Wire::Reset(8)) {
                    return Err(format!("{label}: downstream {downstream:?}").into());
                }
                writeln!(
                    log,
                    "{label}: {evaluated} in-flight items, {} bytes then RST_STREAM",
                    out.len()
                )?;
            }
            // A reset with an error code after a complete response changes
            // nothing (RFC 9113 §8.1: the response is complete; the reset
            // only concerns the request).
            let mut source = Http2ResponseSource::new(responses_assembler(Transport::Sse, limits));
            let complete = h2_wire::transfer(&data_frames(RESPONSES_SSE, 4096));
            let events = h2_wire::feed(&mut source, &complete, now);
            if completed(&events).is_empty() || !failures(&events).is_empty() {
                return Err("the complete response did not assemble".into());
            }
            if source.reset(2) != Ok(Vec::new()) || source.end() != Some(&Http2End::EndStream) {
                return Err("a reset after END_STREAM changed the response".into());
            }
            Ok(())
        },
    );
}

/// The provider cancels first and the agent then disconnects: the signal
/// keeps the first cause, the plugin is told that cause once, and the
/// disconnected rewriter discards the item anyway. And the reverse
/// consequence: an item blocked by an upstream cancellation under `enforce`
/// is still withheld when the agent disconnects, and the disconnect
/// discards it so the downstream stream needs nothing more.
#[test]
fn upstream_cancel_then_downstream_disconnect_discards_the_item() {
    run_logged(
        "upstream_cancel_then_downstream_disconnect_discards_the_item",
        |log| {
            let limits = AssemblyLimits::default();
            let now = Instant::now();
            let mut whole = responses_assembler(Transport::Sse, limits);
            let mut events = whole.push(RESPONSES_SSE, now);
            events.extend(whole.finish(now));
            let all_frames: Vec<FrameRecord> = frames(&events).into_iter().cloned().collect();
            let items = completed(&events);
            let target =
                items.iter().find(|i| i.tool_call().is_some()).ok_or("no tool call")?.clone();
            for (mode, policy) in [
                (PipelineMode::Correct, FallbackPolicy::Passthrough),
                (PipelineMode::Enforce, FallbackPolicy::Block),
            ] {
                let label = format!("{mode:?}/{policy:?}");
                let hang = Arc::new(Hang::default());
                let pipeline = DecisionPipeline::new(
                    "review-rev",
                    mode,
                    policy,
                    DigestKey::new(KEY),
                    limits,
                    vec![
                        stage(Arc::new(Corrector), "review-a", policy),
                        stage(hang.clone(), "review-b", policy),
                    ],
                );
                let mut rewriter = ResponseRewriter::new();
                let mut released = Vec::new();
                for frame in &all_frames {
                    released.extend(rewriter.admit(frame.clone()));
                }
                for item in items.iter().filter(|i| i.item_ref != target.item_ref) {
                    released.extend(rewriter.release_unmodified(item.item_ref));
                }
                let held = rewriter.held_frames();
                if held == 0 {
                    return Err(format!("{label}: the target withholds nothing").into());
                }
                let signal = CancelSignal::new();
                let waker = Waker::from(Arc::new(NoopWaker));
                let mut cx = Context::from_waker(&waker);
                let mut evaluation =
                    Box::pin(pipeline.evaluate_cancellable(target.clone(), &signal));
                if evaluation.as_mut().poll(&mut cx).is_ready() || signal.watchers() != 1 {
                    return Err(format!("{label}: the evaluation is not in flight").into());
                }
                if !signal.cancel(AbortCause::UpstreamCancelled)
                    || signal.cancel(AbortCause::DownstreamDisconnect)
                    || signal.cause() != Some(AbortCause::UpstreamCancelled)
                {
                    return Err(format!("{label}: the first cause did not win").into());
                }
                let Poll::Ready(outcome) = evaluation.as_mut().poll(&mut cx) else {
                    return Err(format!("{label}: the cancelled evaluation is pending").into());
                };
                drop(evaluation);
                let notices = hang.notices.lock().expect("notices").clone();
                if outcome.cancelled() != Some(AbortCause::UpstreamCancelled)
                    || notices.len() != 1
                    || notices[0].cause != Some(AbortCause::UpstreamCancelled)
                    || hang.live.load(Ordering::SeqCst) != 0
                    || signal.watchers() != 0
                {
                    return Err(format!("{label}: outcome or notices {notices:?}").into());
                }
                if policy == FallbackPolicy::Passthrough {
                    // The agent left before the host settled the item.
                    if rewriter.disconnect() != held {
                        return Err(format!("{label}: not every withheld frame discarded").into());
                    }
                    let (decision, out) = rewriter.settle(outcome);
                    if decision.disposition != Disposition::Discarded
                        || decision.kind != DecisionKind::EngineError
                        || decision.delivered_digest.is_some()
                        || decision.correction.is_some()
                        || decision.host_failure
                            != Some(HostFailure::Cancelled(AbortCause::DownstreamDisconnect))
                        || !out.is_empty()
                    {
                        return Err(format!("{label}: {decision:#?}").into());
                    }
                } else {
                    // Blocked first, then the agent leaves.
                    let (decision, out) = rewriter.settle(outcome);
                    if decision.disposition != Disposition::Blocked
                        || !out.is_empty()
                        || rewriter.held_frames() != held
                    {
                        return Err(format!("{label}: {decision:#?}").into());
                    }
                    let mut sink = Http2ResponseSink::new(0);
                    if sink.finish(&Http2End::EndStream, &rewriter).is_some() {
                        return Err(format!("{label}: the stream ended before the block").into());
                    }
                    if rewriter.disconnect() != held || rewriter.held_frames() != 0 {
                        return Err(format!("{label}: the block survived the disconnect").into());
                    }
                    if sink.finish(&Http2End::EndStream, &rewriter) != Some(Vec::new()) {
                        return Err(format!("{label}: frames for a gone client").into());
                    }
                }
                if !rewriter.admit(all_frames[0].clone()).is_empty()
                    || rewriter.discarded_frames() != held + 1
                    || released.iter().any(|f| f.rewritten)
                {
                    return Err(format!("{label}: released after the disconnect").into());
                }
                writeln!(log, "{label}: first cause kept, {held} frames discarded")?;
            }
            Ok(())
        },
    );
}

/// Released frames of exactly `max - 1`, `max`, `max + 1`, `2 * max` and
/// `2 * max + 1` bytes become zero-copy DATA frames of at most the clamped
/// `SETTINGS_MAX_FRAME_SIZE`, and a real `h2` client receives the same
/// bytes.
#[test]
fn http2_sink_rechunks_at_exact_frame_size_boundaries() {
    run_logged(
        "http2_sink_rechunks_at_exact_frame_size_boundaries",
        |log| {
            for advertised in [16_384_u32, 65_535] {
                let max = advertised as usize;
                for length in [1, max - 1, max, max + 1, 2 * max, 2 * max + 1] {
                    let bytes: Arc<[u8]> = (0..length).map(|i| (i % 251) as u8).collect();
                    let mut sink = Http2ResponseSink::new(advertised);
                    let out = sink.send(vec![ReleasedFrame {
                        id: ah_active_proxy::FrameId(7),
                        bytes: bytes.clone(),
                        rewritten: true,
                        carrier: FrameCarrier::Body,
                    }]);
                    let mut offset = 0;
                    for frame in &out {
                        let Http2Frame::Data {
                            payload,
                            end_stream: false,
                        } = frame
                        else {
                            return Err(format!("{advertised}/{length}: {frame:?}").into());
                        };
                        if payload.is_empty()
                            || payload.len() > max
                            || payload.as_ptr() != bytes[offset..].as_ptr()
                        {
                            return Err(format!(
                                "{advertised}/{length}: DATA of {} at {offset}",
                                payload.len()
                            )
                            .into());
                        }
                        offset += payload.len();
                    }
                    if offset != length || out.len() != length.div_ceil(max) {
                        return Err(format!("{advertised}/{length}: {} frames", out.len()).into());
                    }
                    if advertised == 16_384 {
                        let mut wire = wire_of(&out);
                        wire.extend(wire_of(
                            &sink
                                .finish(&Http2End::EndStream, &ResponseRewriter::new())
                                .ok_or("withheld")?,
                        ));
                        if received_data(&h2_wire::transfer(&wire)) != bytes[..] {
                            return Err(format!("{length}: h2 delivered other bytes").into());
                        }
                    }
                }
            }
            writeln!(log, "frame-size boundaries hold")?;
            Ok(())
        },
    );
}

/// A WebSocket message over the frame limit, arriving in the middle of an
/// open item as hundreds of continuation frames with pings in between, is
/// reassembled by tungstenite and passed through losslessly: one typed
/// stream failure with the exact violation, the open item failed, and
/// every message — the oversized one, the pings and everything after —
/// re-sent as exactly the message received.
#[test]
fn oversized_websocket_message_from_continuation_frames_passes_through() {
    run_logged(
        "oversized_websocket_message_from_continuation_frames_passes_through",
        |log| {
            const LIMIT: u64 = 256 * 1024;
            let limits = AssemblyLimits {
                max_frame_bytes: LIMIT,
                ..AssemblyLimits::default()
            };
            let mut messages: Vec<Message> =
                sse_payloads(RESPONSES_SSE).into_iter().map(Message::text).collect();
            let text_delta = messages
                .iter()
                .position(|m| m.to_text().is_ok_and(|t| t.contains("output_text.delta")))
                .ok_or("no text delta")?;
            let big = format!(
                r#"{{"type":"response.output_text.delta","sequence_number":7,"item_id":"msg_68dd3a20417c8191b2c3d4e5f6a7b8c90c9d2e4f6a8b0c1d","output_index":1,"content_index":0,"delta":"{}"}}"#,
                "y".repeat(LIMIT as usize)
            );
            let big_at = text_delta + 1;
            messages.insert(big_at, Message::text(big.clone()));
            let wire = ws_wire::encode(
                &messages,
                &mut |index, length| {
                    if index == big_at {
                        (997..length).step_by(997).collect()
                    } else {
                        Vec::new()
                    }
                },
                true,
            );
            let cuts: Vec<usize> = (1..wire.len()).step_by(1499).collect();
            let received = ws_wire::decode(&wire, &cuts);
            let pings = received.iter().filter(|m| m.is_ping()).count();
            if pings < 250 || received.iter().filter(|m| !m.is_ping()).count() != messages.len() {
                return Err(format!("{pings} pings, {} messages", received.len()).into());
            }
            let now = Instant::now();
            let mut ws = responses_assembler(Transport::WebSocket, limits);
            let mut events = Vec::new();
            for message in &received {
                events.extend(ws.push_websocket(message, now).ok_or("a message")?);
            }
            let failed: Vec<_> = events
                .iter()
                .filter_map(|e| match e {
                    AssemblyEvent::StreamFailed(f) => Some(f.clone()),
                    _ => None,
                })
                .collect();
            let violation_ok = failed.len() == 1
                && matches!(failed[0].kind, StreamFailureKind::LimitExceeded(v)
                    if v.limit == LimitKind::FrameBytes && v.maximum == LIMIT && v.observed == LIMIT + 1);
            let bypass_big = frames(&events)
                .iter()
                .find(|f| f.kind == FrameKind::Bypass)
                .map(|f| (f.carrier, f.raw.to_vec()));
            if !violation_ok
                || bypass_big
                    != Some((
                        FrameCarrier::Message(MessageKind::Text),
                        big.clone().into_bytes(),
                    ))
                || !failures(&events)
                    .iter()
                    .any(|k| matches!(k, ItemFailureKind::StreamFailed { .. }))
            {
                return Err(format!("stream failure {failed:?}").into());
            }
            let mut rewriter = ResponseRewriter::new();
            let mut sent = Vec::new();
            for event in events {
                match event {
                    AssemblyEvent::Frame(frame) => sent.extend(rewriter.admit(frame)),
                    AssemblyEvent::ItemFailed(f) => {
                        sent.extend(rewriter.release_unmodified(f.item))
                    }
                    AssemblyEvent::ItemCompleted(i) => {
                        sent.extend(rewriter.release_unmodified(i.item_ref));
                    }
                    _ => {}
                }
            }
            let out: Vec<Message> = sent.iter().filter_map(ReleasedFrame::to_message).collect();
            if out != received || rewriter.held_frames() != 0 || sent.iter().any(|f| f.rewritten) {
                return Err("the connection did not pass through losslessly".into());
            }
            writeln!(
                log,
                "{} messages ({pings} pings) passed through after the limit",
                received.len()
            )?;
            Ok(())
        },
    );
}

/// A WebSocket response whose stream failed still ends: at its terminal
/// event, at a close message, when the oversized message is itself the
/// terminal event, and after a transport mismatch — but not at a later
/// non-terminal or unparseable message. So the proxy's `is_finished()`
/// routing gives the next response on the same connection a fresh
/// assembler instead of passing every later Codex turn through undecoded.
#[test]
fn websocket_response_after_a_stream_failure_still_ends_at_its_terminal_event() {
    run_logged(
        "websocket_response_after_a_stream_failure_still_ends_at_its_terminal_event",
        |log| {
            let now = Instant::now();
            let events: Vec<Message> =
                sse_payloads(RESPONSES_SSE).into_iter().map(Message::text).collect();
            // A limit every fixture event fits, and messages over it.
            let largest = events.iter().map(Message::len).max().ok_or("no event")?;
            let limits = AssemblyLimits {
                max_frame_bytes: largest as u64 + 16,
                ..AssemblyLimits::default()
            };
            let pad = "z".repeat(largest + 16);
            let created = Message::text(
                r#"{"type":"response.created","sequence_number":0,"response":{"id":"r1","status":"in_progress"}}"#,
            );
            let oversized =
                Message::text(format!(r#"{{"type":"response.x_future","pad":"{pad}"}}"#));
            let completed_msg = Message::text(
                r#"{"type":"response.completed","sequence_number":3,"response":{"id":"r1","status":"completed","output":[]}}"#,
            );
            let oversized_terminal = Message::text(format!(
                r#"{{"type":"response.completed","sequence_number":3,"response":{{"id":"r1","status":"completed","output":[{{"type":"message","pad":"{pad}"}}]}}}}"#
            ));
            let not_terminal = [
                Message::text(r#"{"type":"response.output_text.delta","delta":"x"}"#),
                Message::text(r#"{"kind":"response.completed"}"#),
                Message::text("not json: response.completed"),
                Message::Binary(vec![0xff, 0x00]),
                Message::Ping(b"keepalive".to_vec()),
                Message::Pong(Vec::new()),
            ];
            for (label, failing, ending) in [
                (
                    "terminal after limit",
                    Some(oversized.clone()),
                    Some(completed_msg.clone()),
                ),
                (
                    "close after limit",
                    Some(oversized.clone()),
                    Some(Message::Close(None)),
                ),
                ("oversized terminal", None, Some(oversized_terminal)),
                (
                    "error after mismatch",
                    None,
                    Some(Message::text(
                        r#"{"type":"error","code":"server_error","message":"boom"}"#,
                    )),
                ),
            ] {
                let mut first = responses_assembler(Transport::WebSocket, limits);
                let mut got = first.push_websocket(&created, now).ok_or("a message")?;
                if label == "error after mismatch" {
                    got.extend(first.push(b"data: {}\n\n", now));
                }
                if let Some(failing) = &failing {
                    got.extend(first.push_websocket(failing, now).ok_or("a message")?);
                }
                if label != "oversized terminal" {
                    if !got.iter().any(|e| matches!(e, AssemblyEvent::StreamFailed(_))) {
                        return Err(format!("{label}: the stream did not fail").into());
                    }
                    for message in &not_terminal {
                        got.extend(first.push_websocket(message, now).ok_or("a message")?);
                        if first.is_finished() {
                            return Err(format!("{label}: {message:?} ended the response").into());
                        }
                    }
                }
                let ending = ending.ok_or("no ending")?;
                got.extend(first.push_websocket(&ending, now).ok_or("a message")?);
                if !got.iter().any(|e| matches!(e, AssemblyEvent::StreamFailed(_)))
                    || !first.is_finished()
                {
                    return Err(format!("{label}: finished {}", first.is_finished()).into());
                }
                // Every message passed through intact, the ending included.
                let last = frames(&got).last().copied().ok_or("no frame")?.clone();
                if last.kind != FrameKind::Bypass
                    || ah_active_proxy::websocket::message_of(
                        match last.carrier {
                            FrameCarrier::Message(kind) => kind,
                            FrameCarrier::Body => return Err("a body frame".into()),
                        },
                        &last.raw,
                    ) != ending
                {
                    return Err(format!("{label}: the ending did not pass through").into());
                }
                // The next response on the connection assembles normally.
                let mut next = responses_assembler(Transport::WebSocket, limits);
                let items: Vec<AssemblyEvent> = events
                    .iter()
                    .flat_map(|m| next.push_websocket(m, now).unwrap_or_default())
                    .collect();
                if completed(&items).is_empty()
                    || !failures(&items).is_empty()
                    || !next.is_finished()
                {
                    return Err(format!("{label}: the next response did not assemble").into());
                }
                writeln!(log, "{label}: the failed response ended")?;
            }
            Ok(())
        },
    );
}

// ------------------------------------------- bypassed WebSocket response end

/// Limits under which the decoder judges an event by its content alone:
/// no depth or token limit refuses any payload these tests push.
fn unbounded_limits() -> AssemblyLimits {
    AssemblyLimits {
        max_json_depth: 100_000,
        max_json_tokens: u64::MAX,
        ..AssemblyLimits::default()
    }
}

/// How a WebSocket response's stream fails into bypass before the message
/// under test.
#[derive(Clone, Copy, Debug)]
enum Failure {
    /// A message over `max_frame_bytes`.
    Limit,
    /// Body bytes pushed into the WebSocket assembler.
    Mismatch,
}

/// A WebSocket assembler of `format` whose stream already failed by
/// `failure`, checked to be in bypass and not finished.
fn bypassed(
    format: WireFormat,
    failure: Failure,
    now: Instant,
) -> Result<ItemAssembler, Box<dyn Error>> {
    let limits = match failure {
        Failure::Limit => AssemblyLimits {
            max_frame_bytes: 64,
            ..unbounded_limits()
        },
        Failure::Mismatch => unbounded_limits(),
    };
    let mut assembler =
        ItemAssembler::new(format, Transport::WebSocket, limits, ItemSelection::ALL);
    let events = match failure {
        Failure::Limit => {
            let oversized = format!(
                r#"{{"type":"response.x_future","pad":"{}"}}"#,
                "z".repeat(64)
            );
            assembler.push_message(MessageKind::Text, oversized.as_bytes(), now)
        }
        Failure::Mismatch => assembler.push(b"data: {}\n\n", now),
    };
    let failed = events.iter().any(|event| match (event, failure) {
        (AssemblyEvent::StreamFailed(failed), Failure::Limit) => matches!(
            &failed.kind,
            StreamFailureKind::LimitExceeded(violation) if violation.limit == LimitKind::FrameBytes
        ),
        (AssemblyEvent::StreamFailed(failed), Failure::Mismatch) => {
            failed.kind
                == StreamFailureKind::TransportMismatch {
                    expected: Transport::WebSocket,
                    received: Transport::Sse,
                }
        }
        _ => false,
    });
    if !failed || assembler.is_finished() {
        return Err(format!(
            "{format:?} {failure:?}: failed {failed}, finished {}",
            assembler.is_finished()
        )
        .into());
    }
    Ok(assembler)
}

/// Whether `payload` as a `kind` message ends a fresh, still-decoding
/// OpenAI Responses WebSocket response under [`unbounded_limits`].
fn decoder_ends(kind: MessageKind, payload: &[u8], now: Instant) -> bool {
    let mut assembler = responses_assembler(Transport::WebSocket, unbounded_limits());
    assembler.push_message(kind, payload, now);
    assembler.is_finished()
}

/// The pushed message was released as exactly one untouched bypass frame.
fn passed_through(events: &[AssemblyEvent], kind: MessageKind, payload: &[u8]) -> bool {
    match frames(events).as_slice() {
        [frame] => {
            frame.kind == FrameKind::Bypass
                && frame.carrier == FrameCarrier::Message(kind)
                && &*frame.raw == payload
        }
        _ => false,
    }
}

/// Every OpenAI Responses terminal event, `response.incomplete` and
/// `response.failed` included, ends a WebSocket response whose stream
/// already failed, as a text or a binary message, after a frame-limit
/// failure and after a transport mismatch, and passes through untouched.
#[test]
fn bypassed_websocket_response_ends_at_every_terminal_event_type() {
    run_logged(
        "bypassed_websocket_response_ends_at_every_terminal_event_type",
        |log| {
            let now = Instant::now();
            let terminals = [
                r#"{"type":"response.completed","sequence_number":7,"response":{"id":"r1","status":"completed","output":[]}}"#,
                r#"{"type":"response.incomplete","sequence_number":7,"response":{"id":"r1","status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[]}}"#,
                r#"{"type":"response.failed","sequence_number":7,"response":{"id":"r1","status":"failed","error":{"code":"server_error","message":"boom"},"output":[]}}"#,
                r#"{"type":"error","sequence_number":7,"code":"server_error","message":"boom"}"#,
            ];
            for terminal in terminals {
                // The decoder itself ends at the same event.
                if !decoder_ends(MessageKind::Text, terminal.as_bytes(), now) {
                    return Err(format!("the decoder does not end at {terminal}").into());
                }
                for failure in [Failure::Limit, Failure::Mismatch] {
                    for kind in [MessageKind::Text, MessageKind::Binary] {
                        let mut assembler = bypassed(WireFormat::OpenAiResponses, failure, now)?;
                        let events = assembler.push_message(kind, terminal.as_bytes(), now);
                        if !assembler.is_finished() {
                            return Err(format!(
                                "{failure:?} {kind:?}: {terminal} did not end the response"
                            )
                            .into());
                        }
                        if !passed_through(&events, kind, terminal.as_bytes()) {
                            return Err(format!(
                                "{failure:?} {kind:?}: {terminal} did not pass through"
                            )
                            .into());
                        }
                        writeln!(log, "{failure:?} {kind:?} ended at {terminal}")?;
                    }
                }
            }
            Ok(())
        },
    );
}

/// A WebSocket message that reaches an SSE or JSON assembler is a transport
/// mismatch. It never ends that response, not even a close or a Responses
/// terminal event: an HTTP response ends only at `finish`, at the end of
/// its body, and the body bytes after the stray messages still pass
/// through.
#[test]
fn websocket_messages_never_end_an_sse_or_json_response() {
    run_logged(
        "websocket_messages_never_end_an_sse_or_json_response",
        |log| {
            let now = Instant::now();
            let messages: [(MessageKind, &[u8]); 6] = [
                (
                    MessageKind::Text,
                    br#"{"type":"response.completed","response":{"id":"r1","output":[]}}"#,
                ),
                (
                    MessageKind::Binary,
                    br#"{"type":"response.incomplete","response":{"id":"r1","output":[]}}"#,
                ),
                (
                    MessageKind::Text,
                    br#"{"type":"response.failed","response":{"id":"r1","output":[]}}"#,
                ),
                (MessageKind::Text, br#"{"type":"error","message":"boom"}"#),
                (MessageKind::Close, b""),
                (MessageKind::Close, b"\x03\xe8bye"),
            ];
            for transport in [Transport::Sse, Transport::Json] {
                let (head, tail): (&[u8], &[u8]) = match transport {
                    Transport::Sse => (
                        b"data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\n",
                        b"data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"output\":[]}}\n\n",
                    ),
                    _ => (b"{\"id\":\"r1\",\"output\":[", b"]}"),
                };
                // Each message first (the one that causes the mismatch),
                // then every other message after it.
                for first in 0..messages.len() {
                    let mut assembler = responses_assembler(transport, unbounded_limits());
                    let mut events = assembler.push(head, now);
                    for (kind, payload) in messages.iter().cycle().skip(first).take(messages.len())
                    {
                        let got = assembler.push_message(*kind, payload, now);
                        let through = frames(&got).iter().any(|frame| {
                            frame.kind == FrameKind::Bypass
                                && frame.carrier == FrameCarrier::Message(*kind)
                                && &*frame.raw == *payload
                        });
                        events.extend(got);
                        if !through || assembler.is_finished() {
                            return Err(format!(
                                "{transport:?}: {kind:?} {} passed through {through}, finished {}",
                                String::from_utf8_lossy(payload),
                                assembler.is_finished()
                            )
                            .into());
                        }
                    }
                    let mismatch = StreamFailureKind::TransportMismatch {
                        expected: transport,
                        received: Transport::WebSocket,
                    };
                    if !events.iter().any(|event| {
                        matches!(event, AssemblyEvent::StreamFailed(failed) if failed.kind == mismatch)
                    }) {
                        return Err(format!("{transport:?}: no transport mismatch").into());
                    }
                    let rest = assembler.push(tail, now);
                    let through = frames(&rest)
                        .iter()
                        .any(|frame| frame.kind == FrameKind::Bypass && &*frame.raw == tail);
                    if !through || assembler.is_finished() {
                        return Err(format!(
                            "{transport:?}: the body after the messages passed through {through}, finished {}",
                            assembler.is_finished()
                        )
                        .into());
                    }
                    assembler.finish(now);
                    if !assembler.is_finished() {
                        return Err(format!("{transport:?}: finish did not end it").into());
                    }
                    writeln!(log, "{transport:?}, first message {first}: not ended")?;
                }
            }
            Ok(())
        },
    );
}

/// OpenAI Responses is the one provider wire carried over WebSocket
/// (`src/websocket.rs`). A bypassed WebSocket response of any other format
/// is not ended by a Responses terminal event, which its own decoder does
/// not treat as terminal either; a close message ends it.
#[test]
fn bypassed_non_responses_websocket_response_ends_only_at_close() {
    run_logged(
        "bypassed_non_responses_websocket_response_ends_only_at_close",
        |log| {
            let now = Instant::now();
            let responses_terminals: [&[u8]; 3] = [
                br#"{"type":"response.completed","response":{"id":"r1","status":"completed","output":[]}}"#,
                br#"{"type":"response.incomplete","response":{"id":"r1","status":"incomplete","output":[]}}"#,
                br#"{"type":"response.failed","response":{"id":"r1","status":"failed","output":[]}}"#,
            ];
            for format in [
                WireFormat::OpenAiChatCompletions,
                WireFormat::AnthropicMessages,
                WireFormat::GeminiGenerateContent,
            ] {
                for terminal in responses_terminals {
                    let mut decoding = ItemAssembler::new(
                        format,
                        Transport::WebSocket,
                        unbounded_limits(),
                        ItemSelection::ALL,
                    );
                    decoding.push_message(MessageKind::Text, terminal, now);
                    if decoding.is_finished() {
                        return Err(format!("{format:?}: the decoder ended").into());
                    }
                }
                for failure in [Failure::Limit, Failure::Mismatch] {
                    let mut assembler = bypassed(format, failure, now)?;
                    for terminal in responses_terminals {
                        for kind in [MessageKind::Text, MessageKind::Binary] {
                            let events = assembler.push_message(kind, terminal, now);
                            if assembler.is_finished() || !passed_through(&events, kind, terminal) {
                                return Err(format!(
                                    "{format:?} {failure:?} {kind:?}: {} ended the response or did not pass through",
                                    String::from_utf8_lossy(terminal)
                                )
                                .into());
                            }
                        }
                    }
                    let events = assembler.push_message(MessageKind::Close, b"\x03\xe8", now);
                    if !assembler.is_finished()
                        || !passed_through(&events, MessageKind::Close, b"\x03\xe8")
                    {
                        return Err(
                            format!("{format:?} {failure:?}: the close did not end it").into()
                        );
                    }
                    writeln!(log, "{format:?} {failure:?}: ended only at the close")?;
                }
            }
            Ok(())
        },
    );
}

/// One differential case: a label, the message, and whether it ends the
/// response.
type Case = (&'static str, (MessageKind, Vec<u8>), bool);

/// A bypassed WebSocket response ends at exactly the payloads at which the
/// decoder ends a decoding one: a valid UTF-8 JSON document whose top level
/// is an object whose last `type` member is a terminal event type. An
/// array or a string holding a terminal type, a later non-terminal `type`
/// member, invalid UTF-8, an out-of-range number or a lone surrogate in an
/// unrelated member, nesting past serde_json's 128 levels, and trailing
/// bytes end neither. Every OpenAI Responses fixture event agrees too.
#[test]
fn bypassed_terminal_detection_agrees_with_the_decoder() {
    run_logged(
        "bypassed_terminal_detection_agrees_with_the_decoder",
        |log| {
            let now = Instant::now();
            let nested = |depth: usize| {
                format!(
                    r#"{{"type":"response.completed","deep":{}0{}}}"#,
                    "[".repeat(depth),
                    "]".repeat(depth)
                )
                .into_bytes()
            };
            let text = |payload: &[u8]| (MessageKind::Text, payload.to_vec());
            let mut corpus: Vec<Case> = vec![
                ("plain", text(br#"{"type":"response.completed"}"#), true),
                (
                    "binary",
                    (
                        MessageKind::Binary,
                        br#"{"type":"response.failed"}"#.to_vec(),
                    ),
                    true,
                ),
                (
                    "whitespace",
                    text(b" \t\r\n{\"type\":\"response.incomplete\"} \n"),
                    true,
                ),
                (
                    "type not first",
                    text(br#"{"sequence_number":9,"type":"error"}"#),
                    true,
                ),
                (
                    "nested type too",
                    text(br#"{"type":"response.failed","response":{"type":"x"}}"#),
                    true,
                ),
                (
                    "escaped key",
                    text(br#"{"t\u0079pe":"response.completed"}"#),
                    true,
                ),
                (
                    "escaped value",
                    text(br#"{"type":"response.complete\u0064"}"#),
                    true,
                ),
                (
                    "duplicate, last terminal",
                    text(br#"{"type":"response.created","type":"response.completed"}"#),
                    true,
                ),
                (
                    "duplicate after a number",
                    text(br#"{"type":5,"type":"error"}"#),
                    true,
                ),
                (
                    "duplicate after an object",
                    text(br#"{"type":{"a":[1,{"type":"x"}]},"type":"response.failed"}"#),
                    true,
                ),
                (
                    "big integer",
                    text(br#"{"type":"response.completed","n":123456789012345678901234567890}"#),
                    true,
                ),
                (
                    "every scalar kind",
                    text(br#"{"type":"error","f":-1.5e3,"u":7,"i":-7,"b":true,"z":null,"s":"\u00e9"}"#),
                    true,
                ),
                ("nested 120", (MessageKind::Text, nested(120)), true),
                ("array form", text(br#"["response.completed"]"#), false),
                ("array form, spaced", text(b" [ \"error\" ] "), false),
                (
                    "array of object",
                    text(br#"[{"type":"response.completed"}]"#),
                    false,
                ),
                ("string", text(br#""response.completed""#), false),
                (
                    "type array",
                    text(br#"{"type":["response.completed"]}"#),
                    false,
                ),
                (
                    "duplicate, last other",
                    text(br#"{"type":"response.completed","type":"response.output_text.delta"}"#),
                    false,
                ),
                (
                    "duplicate, last null",
                    text(br#"{"type":"response.completed","type":null}"#),
                    false,
                ),
                (
                    "duplicate, last number",
                    text(br#"{"type":"response.completed","type":5}"#),
                    false,
                ),
                ("case", text(br#"{"type":"Response.Completed"}"#), false),
                ("suffix", text(br#"{"type":"response.completed "}"#), false),
                (
                    "nested only",
                    text(br#"{"response":{"type":"response.completed"}}"#),
                    false,
                ),
                (
                    "other key",
                    text(br#"{"kind":"response.completed"}"#),
                    false,
                ),
                (
                    "trailing garbage",
                    text(br#"{"type":"response.completed"}x"#),
                    false,
                ),
                (
                    "two documents",
                    text(br#"{"type":"response.completed"}{}"#),
                    false,
                ),
                (
                    "trailing comma",
                    text(br#"{"type":"response.completed",}"#),
                    false,
                ),
                ("truncated", text(br#"{"type":"response.completed""#), false),
                (
                    "byte order mark",
                    text("\u{feff}{\"type\":\"response.completed\"}".as_bytes()),
                    false,
                ),
                (
                    "invalid UTF-8 in a string",
                    (
                        MessageKind::Binary,
                        b"{\"type\":\"response.completed\",\"s\":\"\xff\"}".to_vec(),
                    ),
                    false,
                ),
                (
                    "number out of range",
                    text(br#"{"type":"response.completed","n":1e400}"#),
                    false,
                ),
                (
                    "lone surrogate",
                    text(br#"{"type":"response.completed","s":"\ud800"}"#),
                    false,
                ),
                ("nested 200", (MessageKind::Text, nested(200)), false),
                (
                    "number out of range in an object",
                    text(br#"{"type":"response.completed","r":{"n":1e400}}"#),
                    false,
                ),
                (
                    "number out of range in an array",
                    text(br#"{"type":"response.completed","a":[1e400]}"#),
                    false,
                ),
                (
                    "lone surrogate in an object",
                    text(br#"{"type":"response.completed","r":{"s":"\ud800"}}"#),
                    false,
                ),
                (
                    "lone surrogate in an array",
                    text(br#"{"type":"response.completed","a":["\ud800"]}"#),
                    false,
                ),
                ("empty", text(b""), false),
                ("empty object", text(b"{}"), false),
                ("null", text(b"null"), false),
            ];
            let fixtures: [&[u8]; 2] = [
                RESPONSES_SSE,
                include_bytes!("fixtures/openai_responses_interleaved.sse"),
            ];
            for fixture in fixtures {
                for payload in sse_payloads(fixture) {
                    let ends = decoder_ends(MessageKind::Text, payload.as_bytes(), now);
                    corpus.push(("fixture event", text(payload.as_bytes()), ends));
                }
            }
            if !corpus.iter().any(|(label, _, ends)| *label == "fixture event" && *ends) {
                return Err("no fixture event is terminal".into());
            }
            let mut disagreements = Vec::new();
            for (label, (kind, payload), expected) in &corpus {
                let mut verdicts = vec![("decoder", decoder_ends(*kind, payload, now))];
                for (name, failure) in [
                    ("after limit", Failure::Limit),
                    ("after mismatch", Failure::Mismatch),
                ] {
                    let mut assembler = bypassed(WireFormat::OpenAiResponses, failure, now)?;
                    let events = assembler.push_message(*kind, payload, now);
                    if !passed_through(&events, *kind, payload) {
                        return Err(format!("{label} {name}: did not pass through").into());
                    }
                    verdicts.push((name, assembler.is_finished()));
                }
                writeln!(log, "{label}: expected {expected}, {verdicts:?}")?;
                if verdicts.iter().any(|(_, ends)| ends != expected) {
                    disagreements.push(format!(
                        "{label} ({}): expected {expected}, got {verdicts:?}",
                        String::from_utf8_lossy(&payload[..payload.len().min(80)])
                    ));
                }
            }
            if !disagreements.is_empty() {
                return Err(disagreements.join("\n").into());
            }
            writeln!(log, "{} payloads agree", corpus.len())?;
            Ok(())
        },
    );
}
