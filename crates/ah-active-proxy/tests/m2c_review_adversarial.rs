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
//! * A WebSocket terminal event that the decoder refuses as undecodable
//!   (over the JSON depth or token limit) still ends its response, with a
//!   typed record of what was not decoded, so the next response on the
//!   connection assembles in a fresh assembler; no other undecodable
//!   message ends a response, and the same event over SSE, JSON and HTTP/2
//!   keeps its existing behavior.
//! * serde_json's private raw-value key (`$serde_json::private::RawValue`,
//!   which `serde_json::Value` with the `raw_value` feature replaces by the
//!   document in its string) is an ordinary key on every path: a message
//!   cannot make itself mean another one, a document inside the key's
//!   string never passes the JSON depth or token limits, and tool
//!   arguments, proposals and serialized items read it as an ordinary key.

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
    AbortCause, ArgumentCarrier, AssemblyEvent, AssemblyLimits, CancelNotice, CancelSignal,
    CorrectionPlugin, DecisionKind, DecisionPipeline, DigestKey, Disposition, EvaluationRequest,
    FrameCarrier, FrameId, FrameKind, FrameRecord, HostFailure, Http2End, Http2Frame,
    Http2ResponseSink, Http2ResponseSource, ItemAssembler, ItemBody, ItemDecision, ItemFailure,
    ItemFailureKind, ItemIdentity, ItemPosition, ItemRef, ItemSelection, ItemTransaction,
    JsonArguments, LifecycleEvent, LifecycleKind, LimitKind, LimitViolation, LogicalItem,
    MessageKind, NormalizedUsage, PipelineMode, PipelineOutcome, PipelineStage, PluginFuture,
    Proposal, ReleaseGate, ReleasedFrame, Replacement, ResponseRewriter, RuleRevision,
    StageDecision, StageOrdinal, StageResult, StreamFailureKind, ToolCallItem, ToolInput,
    Transport, UndecodableCause, UndecodedTerminal, UsageReport, WireFormat,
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

/// Whether `payload` as a `kind` message ends a fresh, still-decoding
/// OpenAI Responses WebSocket response under `limits`, and whether the
/// decoder refused it as undecodable. The message must pass through as one
/// verbatim frame, and a refused message must end the response exactly when
/// an [`UndecodedTerminal`] for its frame reports the end.
fn decoding_verdict(
    kind: MessageKind,
    payload: &[u8],
    limits: AssemblyLimits,
    now: Instant,
) -> Result<(bool, bool), String> {
    let mut assembler = responses_assembler(Transport::WebSocket, limits);
    let events = assembler.push_message(kind, payload, now);
    let frames = frames(&events);
    let [frame] = frames.as_slice() else {
        return Err(format!("{} frames", frames.len()));
    };
    if &*frame.raw != payload || frame.carrier != FrameCarrier::Message(kind) {
        return Err("the frame is not the verbatim message".to_owned());
    }
    let refused = matches!(frame.kind, FrameKind::Undecodable { .. });
    let reported = events.iter().any(
        |event| matches!(event, AssemblyEvent::UndecodedTerminal(end) if end.frame == frame.id),
    );
    if reported != (refused && assembler.is_finished()) {
        return Err(format!(
            "refused {refused}, finished {}, reported {reported}",
            assembler.is_finished()
        ));
    }
    Ok((assembler.is_finished(), refused))
}

/// `{"$serde_json::private::RawValue": <document as a JSON string>}`: the
/// object serde_json's `Value` (with the `raw_value` feature) would replace
/// by `document`.
fn raw_value_wrapper(document: &str) -> Vec<u8> {
    let mut wrapper = serde_json::Map::new();
    wrapper.insert(
        "$serde_json::private::RawValue".to_owned(),
        serde_json::Value::from(document),
    );
    serde_json::to_vec(&serde_json::Value::Object(wrapper)).expect("serializable")
}

/// Each Responses fixture with its exact event count and the indices of its
/// terminal events (its last event, `response.completed`), stated here
/// rather than taken from the decoder.
const FIXTURE_TERMINALS: [(&str, &[u8], usize, &[usize]); 2] = [
    ("openai_responses_tools.sse", RESPONSES_SSE, 95, &[94]),
    (
        "openai_responses_interleaved.sse",
        include_bytes!("fixtures/openai_responses_interleaved.sse"),
        58,
        &[57],
    ),
];

/// A WebSocket response ends at exactly the payloads at which the decoder
/// ends a decoding one: a valid UTF-8 JSON document whose top level is an
/// object whose last `type` member is a terminal event type. It does so
/// whether the message is decoded, bypassed after a stream failure (frame
/// limit or transport mismatch), or refused by the decoder as over the depth
/// or token limit. An array or a string holding a terminal type, a later
/// non-terminal `type` member, a key that only starts with `type`, a `type`
/// key padded with whitespace inside its quotes (which also does not
/// override the real `type` member), a `Type`, `TYPE` or `tYpE` key, a
/// terminal event only inside the string of serde_json's raw-value key
/// (first, nested, after another member, or escaped), a non-terminal
/// `response.*` type such as `response.queued`, a form feed or
/// other non-JSON whitespace around the event, invalid UTF-8, an
/// out-of-range number or a lone surrogate in an unrelated member, nesting
/// past serde_json's 128 levels, and trailing bytes end none of them; a
/// terminal `type` member beside the raw-value key, or beside a `TYPE` key,
/// ends all of them, decoded (within the limits no payload the decoder
/// refuses ends the response). Every
/// OpenAI Responses fixture event agrees too, against expectations stated
/// per event.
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
                // A key that only starts with `type`, or only begins it: a
                // prefix match on the key would end at these.
                (
                    "key type NUL",
                    text(br#"{"type\u0000":"response.completed"}"#),
                    false,
                ),
                ("key types", text(br#"{"types":"error"}"#), false),
                ("key typ", text(br#"{"typ":"response.failed"}"#), false),
                // A `type` key padded with whitespace inside its quotes is
                // another key to the decoder (`str_field(data, "type")`):
                // trimming the key would end at the first four, and would
                // let the padded key override the real one in the last.
                (
                    "key type, trailing space",
                    text(br#"{"type ":"response.completed"}"#),
                    false,
                ),
                (
                    "key type, leading space",
                    text(br#"{" type":"error"}"#),
                    false,
                ),
                (
                    "key type, tab and line feed around it",
                    text(br#"{"\ttype\n":"response.failed"}"#),
                    false,
                ),
                (
                    "key type padded, after a non-terminal type",
                    text(br#"{"type":"response.output_text.delta"," type ":"response.incomplete"}"#),
                    false,
                ),
                (
                    "key type padded, after a terminal type",
                    text(br#"{"type":"response.completed","type ":"response.output_text.delta"}"#),
                    true,
                ),
                // Non-JSON whitespace around the event: trimming before
                // parsing would end at these (JSON whitespace is only space,
                // tab, line feed and carriage return).
                (
                    "form feed before",
                    text(b"\x0c{\"type\":\"response.completed\"}"),
                    false,
                ),
                (
                    "form feed after",
                    text(b"{\"type\":\"response.completed\"}\x0c"),
                    false,
                ),
                (
                    "vertical tab before",
                    text(b"\x0b{\"type\":\"error\"}"),
                    false,
                ),
                (
                    "no-break space before",
                    text("\u{a0}{\"type\":\"response.failed\"}".as_bytes()),
                    false,
                ),
                // Non-terminal `response.*` types: an over-broad terminal
                // list would end at these.
                (
                    "response.queued",
                    text(
                        br#"{"type":"response.queued","sequence_number":1,"response":{"id":"r1","status":"queued"}}"#,
                    ),
                    false,
                ),
                (
                    "response.created",
                    text(br#"{"type":"response.created","response":{"id":"r1"}}"#),
                    false,
                ),
                (
                    "response.in_progress",
                    text(br#"{"type":"response.in_progress","response":{"id":"r1"}}"#),
                    false,
                ),
                (
                    "response.cancelled",
                    text(br#"{"type":"response.cancelled","response":{"id":"r1"}}"#),
                    false,
                ),
                (
                    "response.output_item.done",
                    text(br#"{"type":"response.output_item.done","item":{"id":"m1","type":"message","content":[]}}"#),
                    false,
                ),
            ];
            // serde_json's `raw_value` key and case variants of `type`, as
            // text and as binary. Every key is an ordinary key to the
            // decoder (plain JSON) and to the predicate: the raw-value key
            // never replaces an object by the document in its string, first
            // or not, nested or not, and escaped or not (serde_json compares
            // keys after unescaping, so the escaped spelling is the same
            // key). A payload that carries a terminal `type` member ends
            // the response, decoded; one whose `type` is only inside the
            // string, or that has only a `Type` or `TYPE` key, does not.
            for (label, payload, expected) in [
                (
                    "raw-value key first, then a terminal type",
                    br#"{"$serde_json::private::RawValue":"1","type":"error"}"#.to_vec(),
                    true,
                ),
                (
                    "raw-value key wrapping a terminal event",
                    br#"{"$serde_json::private::RawValue":"{\"type\":\"response.completed\"}"}"#
                        .to_vec(),
                    false,
                ),
                (
                    "raw-value key wrapping a 10,000-token terminal event",
                    raw_value_wrapper(&format!(
                        r#"{{"type":"response.completed","x":[{}0]}}"#,
                        "0,".repeat(5_000)
                    )),
                    false,
                ),
                (
                    "raw-value key wrapping a 101-deep terminal event",
                    raw_value_wrapper(&format!(
                        r#"{{"type":"response.completed","x":{}0{}}}"#,
                        "[".repeat(100),
                        "]".repeat(100)
                    )),
                    false,
                ),
                (
                    "raw-value key wrapping a non-string, then a terminal type",
                    br#"{"$serde_json::private::RawValue":{"type":"x"},"type":"response.failed"}"#
                        .to_vec(),
                    true,
                ),
                (
                    "raw-value key nested, wrapping malformed JSON",
                    br#"{"type":"response.completed","response":{"$serde_json::private::RawValue":"{"}}"#
                        .to_vec(),
                    true,
                ),
                (
                    "raw-value key nested, beside another member",
                    br#"{"type":"error","e":{"$serde_json::private::RawValue":"1","x":2}}"#.to_vec(),
                    true,
                ),
                (
                    "raw-value key nested in an array",
                    br#"{"type":"response.incomplete","a":[{"$serde_json::private::RawValue":"[]"}]}"#
                        .to_vec(),
                    true,
                ),
                (
                    "raw-value key nested, wrapping a terminal event",
                    br#"{"response":{"$serde_json::private::RawValue":"{\"type\":\"error\"}"}}"#
                        .to_vec(),
                    false,
                ),
                (
                    "raw-value key not first, after a terminal type",
                    br#"{"type":"response.completed","$serde_json::private::RawValue":"{}"}"#.to_vec(),
                    true,
                ),
                (
                    "raw-value key not first, wrapping a terminal event",
                    br#"{"a":1,"$serde_json::private::RawValue":"{\"type\":\"error\"}"}"#.to_vec(),
                    false,
                ),
                (
                    "escaped raw-value key wrapping a terminal event",
                    br#"{"$serde_json::private::Raw\u0056alue":"{\"type\":\"response.completed\"}"}"#
                        .to_vec(),
                    false,
                ),
                (
                    "escaped raw-value key first, then a terminal type",
                    br#"{"$serde_json::private::Raw\u0056alue":"1","type":"error"}"#.to_vec(),
                    true,
                ),
                (
                    "arbitrary-precision number key first, then a terminal type",
                    br#"{"$serde_json::private::Number":"1","type":"response.failed"}"#.to_vec(),
                    true,
                ),
                ("key Type", br#"{"Type":"error"}"#.to_vec(), false),
                ("key TYPE", br#"{"TYPE":"response.completed"}"#.to_vec(), false),
                ("key tYpE", br#"{"tYpE":"response.failed"}"#.to_vec(), false),
                (
                    "key Type, after a non-terminal type",
                    br#"{"type":"response.output_text.delta","Type":"error"}"#.to_vec(),
                    false,
                ),
                (
                    "key TYPE, after a terminal type",
                    br#"{"type":"response.completed","TYPE":"response.output_text.delta"}"#.to_vec(),
                    true,
                ),
            ] {
                for kind in [MessageKind::Text, MessageKind::Binary] {
                    corpus.push((label, (kind, payload.clone()), expected));
                }
            }
            for (name, fixture, count, terminals) in FIXTURE_TERMINALS {
                let payloads = sse_payloads(fixture);
                if payloads.len() != count {
                    return Err(format!("{name}: {} events, not {count}", payloads.len()).into());
                }
                for (index, payload) in payloads.iter().enumerate() {
                    let ends = terminals.contains(&index);
                    corpus.push(("fixture event", text(payload.as_bytes()), ends));
                }
            }
            // Limits that refuse every payload holding an object or an
            // array (depth) or more than one token: the decoder's
            // undecodable path, where the bypass predicate decides the end.
            let over_depth = AssemblyLimits {
                max_json_depth: 0,
                ..unbounded_limits()
            };
            let over_tokens = AssemblyLimits {
                max_json_tokens: 1,
                ..unbounded_limits()
            };
            let mut disagreements = Vec::new();
            let mut refused_ends = 0;
            for (label, (kind, payload), expected) in &corpus {
                // Within the limits a payload the decoder refuses (as
                // malformed) never ends the response.
                let (decoder_ends, malformed) =
                    decoding_verdict(*kind, payload, unbounded_limits(), now)
                        .map_err(|error| format!("{label} decoder: {error}"))?;
                if malformed && decoder_ends {
                    return Err(format!("{label} {kind:?}: malformed, yet it ended").into());
                }
                let mut verdicts = vec![("decoder", decoder_ends)];
                for (name, limits) in [("over depth", over_depth), ("over tokens", over_tokens)] {
                    let (ends, refused) = decoding_verdict(*kind, payload, limits, now)
                        .map_err(|error| format!("{label} {name}: {error}"))?;
                    if !refused && payload.iter().any(|byte| matches!(byte, b'{' | b'[')) {
                        return Err(format!("{label} {name}: not refused").into());
                    }
                    refused_ends += usize::from(refused && ends);
                    verdicts.push((name, ends));
                }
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
                writeln!(log, "{label} {kind:?}: expected {expected}, {verdicts:?}")?;
                if verdicts.iter().any(|(_, ends)| ends != expected) {
                    disagreements.push(format!(
                        "{label} {kind:?} ({}): expected {expected}, got {verdicts:?}",
                        String::from_utf8_lossy(&payload[..payload.len().min(80)])
                    ));
                }
            }
            if !disagreements.is_empty() {
                return Err(disagreements.join("\n").into());
            }
            // Every terminal payload but none other ended through the
            // undecodable path (each is refused under both limits).
            let terminal_payloads = corpus.iter().filter(|(_, _, ends)| *ends).count();
            if refused_ends != 2 * terminal_payloads {
                return Err(format!(
                    "{refused_ends} refused ends for {terminal_payloads} terminal payloads"
                )
                .into());
            }
            writeln!(log, "{} payloads agree", corpus.len())?;
            Ok(())
        },
    );
}

// ------------------------- undecodable WebSocket terminal event (limits)

/// The response identifier of both OpenAI Responses fixtures.
const FIXTURE_RESPONSE_ID: &str = "resp_68dd3a1f5e0c8191b7a2c4d6e8f0a1b30c9d2e4f6a8b0c1d";
/// The first tool call of `openai_responses_tools.sse` (events 12 to 35).
const FIRST_CALL_ITEM_ID: &str = "fc_68dd3a20a6f48191c3d4e5f6a7b8c9d00c9d2e4f6a8b0c1d";
const FIRST_CALL_ID: &str = "call_V2mK8pQ4sX7nR1tY5wZ9bC3d";
/// Events 0 to 20 of `openai_responses_tools.sse`: the text item is
/// complete and the first tool call is open (event 20 is one of its
/// argument deltas).
const MID_FIRST_CALL: usize = 21;
/// Events 0 to 93: all four items are complete; only the terminal
/// `response.completed` (event 94) is missing.
const BEFORE_TERMINAL: usize = 94;

/// How an event exceeds a JSON shape limit while fitting the frame limit.
#[derive(Clone, Copy, Debug)]
enum Over {
    /// Nested past the default `max_json_depth` (64).
    Depth,
    /// Past a `max_json_tokens` lowered to 1,000, as M1 policy may.
    Tokens,
}

impl Over {
    fn limits(self) -> AssemblyLimits {
        match self {
            Over::Depth => AssemblyLimits::default(),
            Over::Tokens => AssemblyLimits {
                max_json_tokens: 1_000,
                ..AssemblyLimits::default()
            },
        }
    }

    /// The violation the meter reports: the first value over the maximum.
    fn violation(self) -> LimitViolation {
        match self {
            Over::Depth => LimitViolation {
                limit: LimitKind::JsonDepth,
                maximum: 64,
                observed: 65,
            },
            Over::Tokens => LimitViolation {
                limit: LimitKind::JsonTokens,
                maximum: 1_000,
                observed: 1_001,
            },
        }
    }

    /// A JSON value that alone exceeds the limit: 70 nested arrays, or an
    /// array of 1,001 numbers (2,003 tokens).
    fn filler(self) -> String {
        match self {
            Over::Depth => format!("{}0{}", "[".repeat(70), "]".repeat(70)),
            Over::Tokens => format!("[{}0]", "0,".repeat(1_000)),
        }
    }
}

/// Every OpenAI Responses terminal event type, as an event of the fixtures'
/// response whose `metadata` (for `error`, `param`) member is `filler`.
fn over_limit_terminals(filler: &str) -> [(&'static str, String); 4] {
    let id = FIXTURE_RESPONSE_ID;
    [
        (
            "response.completed",
            format!(
                r#"{{"type":"response.completed","sequence_number":95,"response":{{"id":"{id}","status":"completed","output":[],"usage":{{"input_tokens":10,"output_tokens":20,"total_tokens":30}},"metadata":{{"x":{filler}}}}}}}"#
            ),
        ),
        (
            "response.incomplete",
            format!(
                r#"{{"type":"response.incomplete","sequence_number":95,"response":{{"id":"{id}","status":"incomplete","incomplete_details":{{"reason":"max_output_tokens"}},"output":[],"metadata":{{"x":{filler}}}}}}}"#
            ),
        ),
        (
            "response.failed",
            format!(
                r#"{{"type":"response.failed","sequence_number":95,"response":{{"id":"{id}","status":"failed","error":{{"code":"server_error","message":"boom"}},"output":[],"metadata":{{"x":{filler}}}}}}}"#
            ),
        ),
        (
            "error",
            format!(
                r#"{{"type":"error","sequence_number":95,"code":"server_error","message":"boom","param":{filler}}}"#
            ),
        ),
    ]
}

/// The proxy's WebSocket loop: one assembler per response, and a fresh one
/// for the next message once the current one `is_finished()`.
struct Connection {
    limits: AssemblyLimits,
    current: ItemAssembler,
    responses: Vec<Vec<AssemblyEvent>>,
}

impl Connection {
    fn new(limits: AssemblyLimits) -> Self {
        Self {
            limits,
            current: responses_assembler(Transport::WebSocket, limits),
            responses: vec![Vec::new()],
        }
    }

    fn push(&mut self, kind: MessageKind, payload: &[u8], now: Instant) {
        if self.current.is_finished() {
            self.current = responses_assembler(Transport::WebSocket, self.limits);
            self.responses.push(Vec::new());
        }
        let events = self.current.push_message(kind, payload, now);
        if let Some(response) = self.responses.last_mut() {
            response.extend(events);
        }
    }
}

/// The events of `payloads` as `kind` messages on a connection of their
/// own, and whether the response ended.
fn alone(
    limits: AssemblyLimits,
    kind: MessageKind,
    payloads: &[String],
    now: Instant,
) -> (Vec<AssemblyEvent>, bool) {
    let mut assembler = responses_assembler(Transport::WebSocket, limits);
    let events = payloads
        .iter()
        .flat_map(|payload| assembler.push_message(kind, payload.as_bytes(), now))
        .collect();
    (events, assembler.is_finished())
}

fn item_failures(events: &[AssemblyEvent]) -> Vec<&ItemFailure> {
    events
        .iter()
        .filter_map(|event| match event {
            AssemblyEvent::ItemFailed(failure) => Some(failure),
            _ => None,
        })
        .collect()
}

fn undecoded_ends(events: &[AssemblyEvent]) -> Vec<&UndecodedTerminal> {
    events
        .iter()
        .filter_map(|event| match event {
            AssemblyEvent::UndecodedTerminal(end) => Some(end),
            _ => None,
        })
        .collect()
}

fn ends_completed(events: &[AssemblyEvent]) -> bool {
    events.iter().any(|event| {
        matches!(
            event,
            AssemblyEvent::Lifecycle(LifecycleEvent {
                kind: LifecycleKind::ResponseCompleted,
                ..
            })
        )
    })
}

/// The failure is the first tool call's, detected at `frame`.
fn is_first_call(failure: &ItemFailure, frame: &FrameRecord) -> bool {
    failure.detected_at == Some(frame.id)
        && failure.identity.item_id.as_deref() == Some(FIRST_CALL_ITEM_ID)
        && failure.identity.call_id.as_deref() == Some(FIRST_CALL_ID)
}

/// A WebSocket terminal event that fits `max_frame_bytes` but exceeds
/// `max_json_depth` or `max_json_tokens` is refused by the decoder, yet it
/// ends its response: every terminal event type, as text and as binary, in
/// the middle of a tool call and after every item completed. The message
/// passes through as one verbatim `Undecodable` frame; the open call fails
/// as `LimitExceeded` at that frame and never completes; an
/// `UndecodedTerminal` names the event type, the response identifier
/// decoded earlier and the violation, and nothing else is reported (no
/// lifecycle, usage or completion from the undecoded event). A release gate
/// releases no frame of the failed call while its failure is unresolved,
/// and every byte, unchanged, once it is. The next response on the
/// connection repeats every identifier and assembles in a fresh assembler
/// exactly as on a connection of its own.
#[test]
fn over_limit_websocket_terminal_event_ends_its_response() {
    run_logged(
        "over_limit_websocket_terminal_event_ends_its_response",
        |log| {
            let now = Instant::now();
            let events = sse_payloads(RESPONSES_SSE);
            for over in [Over::Depth, Over::Tokens] {
                let limits = over.limits();
                let violation = over.violation();
                for (event_type, terminal) in over_limit_terminals(&over.filler()) {
                    // Within the limits the decoder ends at it, and it fits
                    // the frame limit: a genuine terminal event refused only
                    // for its shape.
                    if !decoder_ends(MessageKind::Text, terminal.as_bytes(), now)
                        || terminal.len() as u64 > limits.max_frame_bytes
                    {
                        return Err(
                            format!("{over:?}: {event_type} is not a terminal event").into()
                        );
                    }
                    for kind in [MessageKind::Text, MessageKind::Binary] {
                        let (next_alone, next_finished) = alone(limits, kind, &events, now);
                        if !next_finished
                            || completed(&next_alone).len() != 4
                            || !failures(&next_alone).is_empty()
                        {
                            return Err(format!("{over:?} {kind:?}: the fixture alone").into());
                        }
                        for cut in [MID_FIRST_CALL, BEFORE_TERMINAL] {
                            let label = format!("{over:?} {event_type} {kind:?} after {cut}");
                            let mut connection = Connection::new(limits);
                            for payload in &events[..cut] {
                                connection.push(kind, payload.as_bytes(), now);
                            }
                            if connection.current.is_finished() {
                                return Err(format!("{label}: ended early").into());
                            }
                            let before = connection.responses[0].len();
                            connection.push(kind, terminal.as_bytes(), now);
                            if !connection.current.is_finished() || connection.responses.len() != 1
                            {
                                return Err(format!("{label}: the response did not end").into());
                            }
                            let first = connection.responses[0].clone();
                            let [AssemblyEvent::Frame(frame), rest @ ..] = &first[before..] else {
                                return Err(format!("{label}: no frame first").into());
                            };
                            if frame.kind
                                != (FrameKind::Undecodable {
                                    reason: violation.to_string(),
                                })
                                || &*frame.raw != terminal.as_bytes()
                                || frame.carrier != FrameCarrier::Message(kind)
                                || !frame.carries.is_empty()
                            {
                                return Err(format!("{label}: frame {:?}", frame.kind).into());
                            }
                            let end = AssemblyEvent::UndecodedTerminal(UndecodedTerminal {
                                frame: frame.id,
                                event_type: event_type.to_owned(),
                                response_id: Some(FIXTURE_RESPONSE_ID.to_owned()),
                                cause: UndecodableCause::Limit(violation),
                            });
                            // Exactly: the frame, the open call's typed limit
                            // failure, the end record; no lifecycle, usage or
                            // truncation.
                            let exact = match rest {
                                [AssemblyEvent::ItemFailed(failure), last] => {
                                    cut == MID_FIRST_CALL
                                        && failure.kind == ItemFailureKind::LimitExceeded(violation)
                                        && is_first_call(failure, frame)
                                        && *last == end
                                }
                                [last] => cut == BEFORE_TERMINAL && *last == end,
                                _ => false,
                            };
                            if !exact {
                                return Err(format!("{label}: caused {rest:?}").into());
                            }
                            // Nothing partial: the failed call never
                            // completes, and a gate withholds its frames
                            // until the failure is resolved.
                            let failed: Vec<_> =
                                item_failures(&first).iter().map(|failure| failure.item).collect();
                            let items = completed(&first);
                            let completed_before = if cut == MID_FIRST_CALL { 1 } else { 4 };
                            if items.len() != completed_before
                                || items.iter().any(|item| failed.contains(&item.item_ref))
                            {
                                return Err(format!("{label}: {} completed", items.len()).into());
                            }
                            let mut gate = ReleaseGate::new();
                            let mut released = Vec::new();
                            for event in &first {
                                match event {
                                    AssemblyEvent::Frame(frame) => {
                                        released.extend(gate.admit(frame.clone()));
                                    }
                                    AssemblyEvent::ItemCompleted(item) => {
                                        released.extend(gate.resolve(item.item_ref));
                                    }
                                    _ => {}
                                }
                            }
                            let leaked = released.iter().any(|frame| {
                                frame.carries.iter().any(|carried| failed.contains(&carried.item))
                            });
                            if leaked || (gate.held_frames() == 0) == (cut == MID_FIRST_CALL) {
                                return Err(
                                    format!("{label}: the failed call was not withheld").into()
                                );
                            }
                            for item in &failed {
                                released.extend(gate.resolve(*item));
                            }
                            let bytes: Vec<u8> = released
                                .iter()
                                .flat_map(|frame| frame.raw.iter().copied())
                                .collect();
                            let mut sent = events[..cut].concat().into_bytes();
                            sent.extend_from_slice(terminal.as_bytes());
                            if bytes != sent || gate.held_frames() != 0 {
                                return Err(format!("{label}: not every byte released").into());
                            }
                            // The next response repeats every identifier.
                            for payload in &events {
                                connection.push(kind, payload.as_bytes(), now);
                            }
                            if connection.responses.len() != 2
                                || !connection.current.is_finished()
                                || connection.responses[1] != next_alone
                            {
                                return Err(
                                    format!("{label}: the next response is not fresh").into()
                                );
                            }
                            writeln!(log, "{label}: ended, next response fresh")?;
                        }
                    }
                }
            }
            Ok(())
        },
    );
}

/// A run of responses on one connection, each ending at an over-limit
/// terminal event of another type (text and binary in turn) and each
/// repeating the same identifiers, ends every response at its terminal
/// event: each assembles all four items in its own assembler with no
/// failure and exactly one `UndecodedTerminal`, and a decodable response
/// after the run ends at its own `response.completed`.
#[test]
fn run_of_over_limit_websocket_terminal_events_ends_every_response() {
    run_logged(
        "run_of_over_limit_websocket_terminal_events_ends_every_response",
        |log| {
            let now = Instant::now();
            let events = sse_payloads(RESPONSES_SSE);
            for over in [Over::Depth, Over::Tokens] {
                let mut connection = Connection::new(over.limits());
                let terminals = over_limit_terminals(&over.filler());
                for (n, (event_type, terminal)) in terminals.iter().enumerate() {
                    let kind = if n % 2 == 0 {
                        MessageKind::Text
                    } else {
                        MessageKind::Binary
                    };
                    for payload in &events[..BEFORE_TERMINAL] {
                        connection.push(kind, payload.as_bytes(), now);
                        if connection.current.is_finished() {
                            return Err(format!("{over:?} response {n}: ended early").into());
                        }
                    }
                    connection.push(kind, terminal.as_bytes(), now);
                    if !connection.current.is_finished() || connection.responses.len() != n + 1 {
                        return Err(format!("{over:?} response {n}: did not end").into());
                    }
                    let response = &connection.responses[n];
                    let ends = undecoded_ends(response);
                    let one_end = matches!(ends.as_slice(), [end]
                        if end.event_type == *event_type
                            && end.response_id.as_deref() == Some(FIXTURE_RESPONSE_ID)
                            && end.cause == UndecodableCause::Limit(over.violation()));
                    if completed(response).len() != 4
                        || completed(response) != completed(&connection.responses[0])
                        || !failures(response).is_empty()
                        || !one_end
                    {
                        return Err(format!("{over:?} response {n}: {ends:?}").into());
                    }
                    writeln!(log, "{over:?} response {n} ended at {event_type}")?;
                }
                for payload in &events {
                    connection.push(MessageKind::Text, payload.as_bytes(), now);
                }
                let last = connection.responses.last().ok_or("no response")?;
                if connection.responses.len() != 5
                    || !connection.current.is_finished()
                    || completed(last).len() != 4
                    || !undecoded_ends(last).is_empty()
                    || !ends_completed(last)
                {
                    return Err(format!("{over:?}: the decodable response after the run").into());
                }
            }
            Ok(())
        },
    );
}

/// An `UndecodedTerminal` reports the response identifier only once a
/// decoded event of the response named it, and reports no identifier (not
/// an empty one) otherwise. Every over-limit terminal event type, as text
/// and as binary, ends the response as one verbatim `Undecodable` frame and
/// the end record and nothing else: with `response_id` `None` as the
/// response's first message, after a decoded `response.created` that names
/// no identifier, and after an over-limit `response.created` whose
/// identifier was never decoded; and with the fixture's identifier after the
/// fixture's own `response.created`.
#[test]
fn undecoded_terminal_reports_a_response_id_only_once_one_was_decoded() {
    run_logged(
        "undecoded_terminal_reports_a_response_id_only_once_one_was_decoded",
        |log| {
            let now = Instant::now();
            let events = sse_payloads(RESPONSES_SSE);
            let created = events.first().ok_or("the fixture has no events")?;
            if !created.starts_with(r#"{"type":"response.created""#)
                || !created.contains(FIXTURE_RESPONSE_ID)
            {
                return Err(
                    format!("the fixture does not start at response.created: {created}").into(),
                );
            }
            for over in [Over::Depth, Over::Tokens] {
                let limits = over.limits();
                let violation = over.violation();
                let filler = over.filler();
                let undecoded_created = format!(
                    r#"{{"type":"response.created","sequence_number":0,"response":{{"id":"resp_never_decoded","status":"in_progress","metadata":{{"x":{filler}}}}}}}"#
                );
                // What precedes the terminal event, and the identifier its
                // end record must carry.
                let leads: [(&str, Vec<String>, Option<&str>); 4] = [
                    ("first message", Vec::new(), None),
                    (
                        "after a response.created without an id",
                        vec![
                            r#"{"type":"response.created","sequence_number":0,"response":{"status":"in_progress","output":[]}}"#
                                .to_owned(),
                        ],
                        None,
                    ),
                    (
                        "after an over-limit response.created",
                        vec![undecoded_created],
                        None,
                    ),
                    (
                        "after the fixture's response.created",
                        vec![created.clone()],
                        Some(FIXTURE_RESPONSE_ID),
                    ),
                ];
                for (event_type, terminal) in over_limit_terminals(&filler) {
                    for kind in [MessageKind::Text, MessageKind::Binary] {
                        for (lead, before, response_id) in &leads {
                            let label = format!("{over:?} {event_type} {kind:?} {lead}");
                            let mut assembler = responses_assembler(Transport::WebSocket, limits);
                            for payload in before {
                                assembler.push_message(kind, payload.as_bytes(), now);
                            }
                            if assembler.is_finished() {
                                return Err(format!("{label}: ended early").into());
                            }
                            let got = assembler.push_message(kind, terminal.as_bytes(), now);
                            let [AssemblyEvent::Frame(frame), last] = got.as_slice() else {
                                return Err(format!("{label}: events {got:?}").into());
                            };
                            let end = AssemblyEvent::UndecodedTerminal(UndecodedTerminal {
                                frame: frame.id,
                                event_type: event_type.to_owned(),
                                response_id: response_id.map(str::to_owned),
                                cause: UndecodableCause::Limit(violation),
                            });
                            if frame.kind
                                != (FrameKind::Undecodable {
                                    reason: violation.to_string(),
                                })
                                || &*frame.raw != terminal.as_bytes()
                                || frame.carrier != FrameCarrier::Message(kind)
                                || *last != end
                                || !assembler.is_finished()
                            {
                                return Err(format!(
                                    "{label}: expected {end:?}, got {last:?}, finished {}",
                                    assembler.is_finished()
                                )
                                .into());
                            }
                            writeln!(log, "{label}: ended, response_id {response_id:?}")?;
                        }
                    }
                }
            }
            Ok(())
        },
    );
}

/// Every other way a WebSocket text or binary message can be undecodable
/// in decoding mode leaves its response open: over the depth or token
/// limit without being a terminal event (a non-terminal type,
/// `response.queued`, a key that only starts with `type`, a `type` key
/// padded with whitespace inside its quotes, a `Type` or `TYPE` key, a
/// terminal event only inside the string of serde_json's raw-value key, a
/// terminal type only nested or in an array, a form feed before it,
/// trailing bytes), over a
/// limit and malformed too (a trailing comma, invalid UTF-8, an
/// out-of-range number, a lone surrogate, nesting past 128 levels), and
/// malformed within the limits. Each passes through as one verbatim
/// `Undecodable` frame and fails the open tool call typed (`LimitExceeded`
/// or `UndecodableFrame`); no `UndecodedTerminal` is reported, and the
/// response keeps decoding until its own `response.completed`. An
/// over-limit Responses terminal event does not end a WebSocket response
/// of another wire format either.
#[test]
fn undecodable_websocket_messages_end_a_response_only_at_a_terminal_event() {
    run_logged(
        "undecodable_websocket_messages_end_a_response_only_at_a_terminal_event",
        |log| {
            let now = Instant::now();
            let events = sse_payloads(RESPONSES_SSE);
            let deep = Over::Depth.filler();
            let wide = Over::Tokens.filler();
            let mut invalid_utf8 =
                b"{\"type\":\"response.completed\",\"s\":\"\xff\",\"x\":".to_vec();
            invalid_utf8.extend_from_slice(deep.as_bytes());
            invalid_utf8.push(b'}');
            let depth = Some(LimitKind::JsonDepth);
            let cases: Vec<(&str, Over, Vec<u8>, Option<LimitKind>)> = vec![
                (
                    "over limit, non-terminal",
                    Over::Depth,
                    format!(r#"{{"type":"response.output_item.done","output_index":9,"item":{{"id":"rs_9","type":"reasoning","summary":{deep}}}}}"#).into_bytes(),
                    depth,
                ),
                (
                    "over limit, response.queued",
                    Over::Depth,
                    format!(r#"{{"type":"response.queued","response":{{"id":"r1","metadata":{deep}}}}}"#).into_bytes(),
                    depth,
                ),
                (
                    "over limit, key type NUL",
                    Over::Depth,
                    format!(r#"{{"type\u0000":"response.completed","x":{deep}}}"#).into_bytes(),
                    depth,
                ),
                (
                    "over limit, key type with a trailing space",
                    Over::Depth,
                    format!(r#"{{"type ":"response.completed","x":{deep}}}"#).into_bytes(),
                    depth,
                ),
                (
                    "over limit, key type with a leading space",
                    Over::Depth,
                    format!(r#"{{" type":"error","x":{deep}}}"#).into_bytes(),
                    depth,
                ),
                (
                    "over token limit, key type padded after a non-terminal type",
                    Over::Tokens,
                    format!(r#"{{"type":"response.output_text.delta","\ttype ":"response.failed","x":{wide}}}"#).into_bytes(),
                    Some(LimitKind::JsonTokens),
                ),
                (
                    "over limit, key Type",
                    Over::Depth,
                    format!(r#"{{"Type":"error","x":{deep}}}"#).into_bytes(),
                    depth,
                ),
                (
                    "over limit, key TYPE",
                    Over::Depth,
                    format!(r#"{{"TYPE":"response.completed","x":{deep}}}"#).into_bytes(),
                    depth,
                ),
                (
                    "over token limit, key Type after a non-terminal type",
                    Over::Tokens,
                    format!(r#"{{"type":"response.output_text.delta","Type":"response.failed","x":{wide}}}"#).into_bytes(),
                    Some(LimitKind::JsonTokens),
                ),
                (
                    "over limit, raw-value key wrapping a terminal event",
                    Over::Depth,
                    format!(r#"{{"$serde_json::private::RawValue":"{{\"type\":\"response.completed\"}}","x":{deep}}}"#).into_bytes(),
                    depth,
                ),
                (
                    "over token limit, escaped raw-value key wrapping a terminal event",
                    Over::Tokens,
                    format!(r#"{{"$serde_json::private::Raw\u0056alue":"{{\"type\":\"error\"}}","x":{wide}}}"#).into_bytes(),
                    Some(LimitKind::JsonTokens),
                ),
                (
                    "over limit, raw-value key nested, wrapping a terminal event",
                    Over::Depth,
                    format!(r#"{{"response":{{"$serde_json::private::RawValue":"{{\"type\":\"response.failed\"}}"}},"x":{deep}}}"#).into_bytes(),
                    depth,
                ),
                (
                    "over limit, nested type only",
                    Over::Depth,
                    format!(r#"{{"response":{{"type":"response.completed","x":{deep}}}}}"#).into_bytes(),
                    depth,
                ),
                (
                    "over limit, array form",
                    Over::Depth,
                    format!(r#"[{{"type":"response.completed"}},{deep}]"#).into_bytes(),
                    depth,
                ),
                (
                    "over limit, form feed",
                    Over::Depth,
                    format!("\x0c{{\"type\":\"response.completed\",\"x\":{deep}}}").into_bytes(),
                    depth,
                ),
                (
                    "over limit, trailing comma",
                    Over::Depth,
                    format!(r#"{{"type":"response.completed","x":{deep},}}"#).into_bytes(),
                    depth,
                ),
                ("over limit, invalid UTF-8", Over::Depth, invalid_utf8, depth),
                (
                    "over limit, out-of-range number",
                    Over::Depth,
                    format!(r#"{{"type":"response.failed","n":1e400,"x":{deep}}}"#).into_bytes(),
                    depth,
                ),
                (
                    "over limit, lone surrogate",
                    Over::Depth,
                    format!(r#"{{"type":"error","s":"\ud800","x":{deep}}}"#).into_bytes(),
                    depth,
                ),
                (
                    "over limit, nested 200",
                    Over::Depth,
                    format!(
                        r#"{{"type":"response.completed","x":{}0{}}}"#,
                        "[".repeat(200),
                        "]".repeat(200)
                    )
                    .into_bytes(),
                    depth,
                ),
                (
                    "over token limit, trailing bytes",
                    Over::Tokens,
                    format!(r#"{{"type":"response.incomplete","x":{wide}}}x"#).into_bytes(),
                    Some(LimitKind::JsonTokens),
                ),
                (
                    "trailing comma",
                    Over::Depth,
                    br#"{"type":"response.completed",}"#.to_vec(),
                    None,
                ),
                (
                    "invalid UTF-8",
                    Over::Depth,
                    b"{\"type\":\"error\",\"s\":\"\xff\"}".to_vec(),
                    None,
                ),
                (
                    "out-of-range number",
                    Over::Depth,
                    br#"{"type":"response.failed","n":1e400}"#.to_vec(),
                    None,
                ),
                (
                    "lone surrogate",
                    Over::Depth,
                    br#"{"type":"response.incomplete","s":"\udc00"}"#.to_vec(),
                    None,
                ),
                (
                    "byte order mark",
                    Over::Depth,
                    "\u{feff}{\"type\":\"response.completed\"}".as_bytes().to_vec(),
                    None,
                ),
                (
                    "form feed after",
                    Over::Depth,
                    b"{\"type\":\"error\"}\x0c".to_vec(),
                    None,
                ),
                (
                    "truncated",
                    Over::Tokens,
                    br#"{"type":"response.completed""#.to_vec(),
                    None,
                ),
            ];
            for (label, over, payload, limit) in &cases {
                for kind in [MessageKind::Text, MessageKind::Binary] {
                    let mut assembler = responses_assembler(Transport::WebSocket, over.limits());
                    for event in &events[..MID_FIRST_CALL] {
                        assembler.push_message(kind, event.as_bytes(), now);
                    }
                    let got = assembler.push_message(kind, payload, now);
                    let [
                        AssemblyEvent::Frame(frame),
                        AssemblyEvent::ItemFailed(failure),
                    ] = got.as_slice()
                    else {
                        return Err(format!("{label} {kind:?}: events {got:?}").into());
                    };
                    let FrameKind::Undecodable { reason } = &frame.kind else {
                        return Err(format!("{label} {kind:?}: frame {:?}", frame.kind).into());
                    };
                    let typed = match (&failure.kind, limit) {
                        (ItemFailureKind::LimitExceeded(violation), Some(limit)) => {
                            violation.limit == *limit && *reason == violation.to_string()
                        }
                        (
                            ItemFailureKind::UndecodableFrame {
                                frame: at,
                                reason: why,
                            },
                            None,
                        ) => *at == frame.id && why == reason,
                        _ => false,
                    };
                    if !typed
                        || !is_first_call(failure, frame)
                        || &*frame.raw != payload.as_slice()
                        || assembler.is_finished()
                    {
                        return Err(format!(
                            "{label} {kind:?}: {:?}, finished {}",
                            failure.kind,
                            assembler.is_finished()
                        )
                        .into());
                    }
                    // The response keeps decoding to its own terminal event.
                    let tail =
                        assembler.push_message(kind, events[BEFORE_TERMINAL].as_bytes(), now);
                    if !assembler.is_finished()
                        || !ends_completed(&tail)
                        || !undecoded_ends(&tail).is_empty()
                    {
                        return Err(format!("{label} {kind:?}: did not decode to the end").into());
                    }
                    writeln!(log, "{label} {kind:?}: not an end ({reason})")?;
                }
            }
            for format in [
                WireFormat::OpenAiChatCompletions,
                WireFormat::AnthropicMessages,
                WireFormat::GeminiGenerateContent,
            ] {
                for (event_type, terminal) in over_limit_terminals(&deep) {
                    let mut assembler = ItemAssembler::new(
                        format,
                        Transport::WebSocket,
                        AssemblyLimits::default(),
                        ItemSelection::ALL,
                    );
                    let got = assembler.push_message(MessageKind::Text, terminal.as_bytes(), now);
                    let refused = matches!(frames(&got).as_slice(),
                        [frame] if matches!(frame.kind, FrameKind::Undecodable { .. }));
                    if !refused || assembler.is_finished() || !undecoded_ends(&got).is_empty() {
                        return Err(format!("{format:?}: {event_type} ended it").into());
                    }
                }
            }
            Ok(())
        },
    );
}

/// The same over-limit terminal events over SSE (an HTTP/1.1 body and
/// HTTP/2 DATA frames) and as a JSON body keep their behavior: over SSE the
/// event is one `Undecodable` frame that fails the open call as
/// `LimitExceeded`, nothing reports an `UndecodedTerminal` or a stream
/// failure, and only the end of the body (`finish`, `END_STREAM`) ends the
/// response; a JSON body over the limit is one `Undecodable` frame and a
/// `LimitExceeded` stream failure at offset 0. The same event as a stray
/// WebSocket message in an SSE or JSON body is a transport mismatch that
/// does not end it.
#[test]
fn over_limit_terminal_event_over_sse_json_and_http2_keeps_its_behavior() {
    run_logged(
        "over_limit_terminal_event_over_sse_json_and_http2_keeps_its_behavior",
        |log| {
            let now = Instant::now();
            let events = sse_payloads(RESPONSES_SSE);
            for over in [Over::Depth, Over::Tokens] {
                let limits = over.limits();
                let violation = over.violation();
                let filler = over.filler();
                for (event_type, terminal) in over_limit_terminals(&filler) {
                    let label = format!("{over:?} {event_type}");
                    let mut body: String = events[..MID_FIRST_CALL]
                        .iter()
                        .map(|event| format!("data: {event}\n\n"))
                        .collect();
                    let block = format!("event: {event_type}\ndata: {terminal}\n\n");
                    body.push_str(&block);
                    let mut sse = responses_assembler(Transport::Sse, limits);
                    let got = sse.push(body.as_bytes(), now);
                    let tail_ok = match got.as_slice() {
                        [
                            ..,
                            AssemblyEvent::Frame(frame),
                            AssemblyEvent::ItemFailed(failure),
                        ] => {
                            &*frame.raw == block.as_bytes()
                                && frame.kind
                                    == (FrameKind::Undecodable {
                                        reason: violation.to_string(),
                                    })
                                && failure.kind == ItemFailureKind::LimitExceeded(violation)
                                && is_first_call(failure, frame)
                        }
                        _ => false,
                    };
                    let reported = got.iter().any(|event| {
                        matches!(
                            event,
                            AssemblyEvent::UndecodedTerminal(_) | AssemblyEvent::StreamFailed(_)
                        )
                    });
                    if !tail_ok || reported || sse.is_finished() {
                        return Err(format!("{label}: SSE {got:?}").into());
                    }
                    if !sse.finish(now).is_empty() || !sse.is_finished() {
                        return Err(format!("{label}: SSE finish").into());
                    }
                    // HTTP/2 DATA frames: the same events, ended only by
                    // END_STREAM.
                    let mut h2 =
                        Http2ResponseSource::new(responses_assembler(Transport::Sse, limits));
                    let mut h2_events = Vec::new();
                    for chunk in body.as_bytes().chunks(7) {
                        h2_events.extend(h2.data(chunk, false, now)?);
                    }
                    if h2_events != got || h2.assembler().is_finished() {
                        return Err(format!("{label}: HTTP/2 differs from HTTP/1.1").into());
                    }
                    if !h2.data(&[], true, now)?.is_empty() || !h2.assembler().is_finished() {
                        return Err(format!("{label}: END_STREAM").into());
                    }
                    // A JSON body over the limit.
                    let json = format!(
                        r#"{{"id":"{FIXTURE_RESPONSE_ID}","object":"response","status":"completed","output":[],"metadata":{{"x":{filler}}}}}"#
                    );
                    let mut body_assembler = responses_assembler(Transport::Json, limits);
                    let mut json_events = body_assembler.push(json.as_bytes(), now);
                    json_events.extend(body_assembler.finish(now));
                    let json_ok = match json_events.as_slice() {
                        [
                            AssemblyEvent::Frame(frame),
                            AssemblyEvent::StreamFailed(failed),
                        ] => {
                            &*frame.raw == json.as_bytes()
                                && frame.kind
                                    == (FrameKind::Undecodable {
                                        reason: violation.to_string(),
                                    })
                                && failed.kind == StreamFailureKind::LimitExceeded(violation)
                                && failed.offset == 0
                        }
                        _ => false,
                    };
                    if !json_ok {
                        return Err(format!("{label}: JSON {json_events:?}").into());
                    }
                    // A stray WebSocket message is a transport mismatch.
                    for transport in [Transport::Sse, Transport::Json] {
                        let mut assembler = responses_assembler(transport, limits);
                        let mut stray = assembler.push(b"data: {", now);
                        stray.extend(assembler.push_message(
                            MessageKind::Text,
                            terminal.as_bytes(),
                            now,
                        ));
                        let mismatch = stray.iter().any(|event| {
                            matches!(event, AssemblyEvent::StreamFailed(failed)
                            if failed.kind == StreamFailureKind::TransportMismatch {
                                expected: transport,
                                received: Transport::WebSocket,
                            })
                        });
                        if !mismatch
                            || !undecoded_ends(&stray).is_empty()
                            || assembler.is_finished()
                        {
                            return Err(format!("{label}: stray in {transport:?}").into());
                        }
                    }
                    writeln!(log, "{label}: SSE, HTTP/2 and JSON unchanged")?;
                }
            }
            Ok(())
        },
    );
}

// ------------------------------------------- serde_json's raw-value key

/// serde_json's private `RawValue` key. With the `raw_value` feature on
/// (this crate enables it), `serde_json::Value` replaces an object whose
/// first key is this by the JSON document in its string.
const RAW_VALUE_KEY: &str = "$serde_json::private::RawValue";
/// An ordinary key of the same length, so a payload with it frames,
/// meters and spans exactly as the raw-value payload does.
const ORDINARY_KEY: &str = "$serde_json::private::RawValuE";

/// `document` with `filler` as its first member (an object) or element (an
/// array), so it alone exceeds the limit `filler` was built for.
fn padded(document: &str, filler: &str) -> String {
    let document = document.trim_start();
    let (open, rest) = document.split_at(1);
    let rest = rest.trim_start();
    let separator = if rest.starts_with(['}', ']']) {
        ""
    } else {
        ","
    };
    match open {
        "{" => format!(r#"{{"zz_pad":{filler}{separator}{rest}"#),
        "[" => format!("[{filler}{separator}{rest}"),
        _ => panic!("not an object or array: {document}"),
    }
}

/// `{key: document as a JSON string}`.
fn wrapped(key: &str, document: &str) -> String {
    let mut wrapper = serde_json::Map::new();
    wrapper.insert(key.to_owned(), serde_json::Value::from(document));
    serde_json::Value::Object(wrapper).to_string()
}

/// `body` with every SSE `data:` payload but `[DONE]` replaced by
/// `rewrite(payload)`; every other line is kept.
fn rewrite_sse(body: &[u8], rewrite: impl Fn(&str) -> String) -> String {
    std::str::from_utf8(body)
        .expect("UTF-8 fixture")
        .split_inclusive('\n')
        .map(|line| match line.strip_prefix("data: ") {
            Some(rest) => {
                let payload = rest.trim_end_matches(['\r', '\n']);
                let end = &rest[payload.len()..];
                if payload == "[DONE]" {
                    line.to_owned()
                } else {
                    format!("data: {}{end}", rewrite(payload))
                }
            }
            None => line.to_owned(),
        })
        .collect()
}

/// `events` with every frame's raw bytes dropped: two bodies that differ
/// only in the spelling of one key of equal length compare equal exactly
/// when they were assembled alike.
fn without_raw(events: &[AssemblyEvent]) -> Vec<AssemblyEvent> {
    events
        .iter()
        .map(|event| match event {
            AssemblyEvent::Frame(frame) => AssemblyEvent::Frame(FrameRecord {
                raw: Arc::from(&[][..]),
                ..frame.clone()
            }),
            other => other.clone(),
        })
        .collect()
}

/// Events that only a decoded item, usage or conflict produces.
fn item_or_usage_events(events: &[AssemblyEvent]) -> usize {
    events
        .iter()
        .filter(|event| {
            matches!(
                event,
                AssemblyEvent::ItemCompleted(_)
                    | AssemblyEvent::ItemFailed(_)
                    | AssemblyEvent::RepresentationConflict { .. }
                    | AssemblyEvent::Usage(_)
            )
        })
        .count()
}

fn assemble(
    format: WireFormat,
    transport: Transport,
    limits: AssemblyLimits,
    body: &[u8],
    now: Instant,
) -> (Vec<AssemblyEvent>, bool) {
    let mut assembler = ItemAssembler::new(format, transport, limits, ItemSelection::ALL);
    let mut events = assembler.push(body, now);
    events.extend(assembler.finish(now));
    (events, assembler.is_finished())
}

/// A wire format, its SSE fixture bodies and its JSON fixture body.
type FormatFixtures = (WireFormat, &'static [&'static [u8]], &'static [u8]);

fn unknown_event_frame(events: &[AssemblyEvent], payload: &[u8], kind: MessageKind) -> bool {
    matches!(events, [AssemblyEvent::Frame(frame)]
        if frame.kind == (FrameKind::UnknownEvent { event: None, data_type: None })
            && &*frame.raw == payload
            && frame.carrier == FrameCarrier::Message(kind)
            && frame.carries.is_empty())
}

/// A WebSocket message cannot make itself mean another message through
/// serde_json's raw-value key (the independent review's probe, landed with
/// exact expectations). `{"<raw-value key>":"1","type":"error"}` is a
/// provider `error` event: decoded (not refused as malformed, which
/// `serde_json::Value` would do), it ends the response with its
/// `ProviderError` lifecycle and no `UndecodedTerminal`, and the bypass ends
/// at it too. `{"<raw-value key>":"{\"type\":\"response.completed\"}"}` has
/// no `type` member: an unknown event that ends nothing, decoded or
/// bypassed. The same holds for the escaped spelling of the key. A
/// `response.output_text.delta` of 10,000 tokens and a `response.completed`
/// nested 101 deep, each refused alone by the token or depth limit, are
/// inert inside the key's string: one unknown-event frame, in the middle of
/// a tool call too, after which the response assembles exactly as without
/// it.
#[test]
fn raw_value_key_never_lets_a_websocket_message_reinterpret_itself() {
    run_logged(
        "raw_value_key_never_lets_a_websocket_message_reinterpret_itself",
        |log| {
            let now = Instant::now();
            let tokens = AssemblyLimits {
                max_json_tokens: 1_000,
                ..AssemblyLimits::default()
            };
            for key in [RAW_VALUE_KEY, r"$serde_json::private::Raw\u0056alue"] {
                let error = format!(r#"{{"{key}":"1","type":"error"}}"#);
                let completed = format!(r#"{{"{key}":"{{\"type\":\"response.completed\"}}"}}"#);
                for kind in [MessageKind::Text, MessageKind::Binary] {
                    let label = format!("{key} {kind:?}");
                    for limits in [AssemblyLimits::default(), unbounded_limits()] {
                        let mut assembler = responses_assembler(Transport::WebSocket, limits);
                        let got = assembler.push_message(kind, error.as_bytes(), now);
                        let decoded = match got.as_slice() {
                            [
                                AssemblyEvent::Frame(frame),
                                AssemblyEvent::Lifecycle(lifecycle),
                            ] => {
                                frame.kind
                                    == FrameKind::Event {
                                        event: None,
                                        data_type: "error".to_owned(),
                                    }
                                    && &*frame.raw == error.as_bytes()
                                    && *lifecycle
                                        == LifecycleEvent {
                                            frame: frame.id,
                                            kind: LifecycleKind::ProviderError,
                                            response_id: None,
                                            detail: Some("error".to_owned()),
                                        }
                            }
                            _ => false,
                        };
                        if !decoded || !assembler.is_finished() {
                            return Err(format!("{label}: error event {got:?}").into());
                        }
                        let mut assembler = responses_assembler(Transport::WebSocket, limits);
                        let got = assembler.push_message(kind, completed.as_bytes(), now);
                        if !unknown_event_frame(&got, completed.as_bytes(), kind)
                            || assembler.is_finished()
                        {
                            return Err(format!("{label}: wrapped completed {got:?}").into());
                        }
                    }
                    for failure in [Failure::Limit, Failure::Mismatch] {
                        for (payload, ends) in [(&error, true), (&completed, false)] {
                            let mut assembler =
                                bypassed(WireFormat::OpenAiResponses, failure, now)?;
                            let got = assembler.push_message(kind, payload.as_bytes(), now);
                            if !passed_through(&got, kind, payload.as_bytes())
                                || assembler.is_finished() != ends
                            {
                                return Err(
                                    format!("{label} {failure:?}: {payload} {got:?}").into()
                                );
                            }
                        }
                    }
                    writeln!(
                        log,
                        "{label}: error ends decoded, wrapped completed is inert"
                    )?;
                }
            }
            // Inner documents over the token and the depth limit.
            let events = sse_payloads(RESPONSES_SSE);
            let delta = format!(
                r#"{{"type":"response.output_text.delta","item_id":"x","output_index":0,"content_index":0,"delta":"y","x":[{}0]}}"#,
                "0,".repeat(5_000)
            );
            let deep = format!(
                r#"{{"type":"response.completed","x":{}0{}}}"#,
                "[".repeat(100),
                "]".repeat(100)
            );
            for (name, limits, inner, limit) in [
                ("10,000 tokens", tokens, delta, LimitKind::JsonTokens),
                (
                    "101 deep",
                    AssemblyLimits::default(),
                    deep,
                    LimitKind::JsonDepth,
                ),
            ] {
                for kind in [MessageKind::Text, MessageKind::Binary] {
                    let label = format!("{name} {kind:?}");
                    let mut inner_alone = responses_assembler(Transport::WebSocket, limits);
                    let got = inner_alone.push_message(kind, inner.as_bytes(), now);
                    let refused = matches!(frames(&got).as_slice(), [frame]
                        if matches!(&frame.kind, FrameKind::Undecodable { reason }
                            if reason.starts_with(&format!("{limit:?} limit exceeded"))));
                    if !refused {
                        return Err(format!("{label}: the inner document alone {got:?}").into());
                    }
                    let outer = wrapped(RAW_VALUE_KEY, &inner);
                    let mut fresh = responses_assembler(Transport::WebSocket, limits);
                    let got = fresh.push_message(kind, outer.as_bytes(), now);
                    if !unknown_event_frame(&got, outer.as_bytes(), kind) || fresh.is_finished() {
                        return Err(format!("{label}: fresh {got:?}").into());
                    }
                    // In the middle of the first tool call: nothing fails,
                    // and the response assembles exactly as without it.
                    let mut assembler = responses_assembler(Transport::WebSocket, limits);
                    let mut all = Vec::new();
                    for event in &events[..MID_FIRST_CALL] {
                        all.extend(assembler.push_message(kind, event.as_bytes(), now));
                    }
                    let got = assembler.push_message(kind, outer.as_bytes(), now);
                    if !unknown_event_frame(&got, outer.as_bytes(), kind) {
                        return Err(format!("{label}: mid call {got:?}").into());
                    }
                    for event in &events[MID_FIRST_CALL..] {
                        all.extend(assembler.push_message(kind, event.as_bytes(), now));
                    }
                    let (reference, _) = alone(limits, kind, &events, now);
                    let (items, expected) = (completed(&all), completed(&reference));
                    if !assembler.is_finished()
                        || items.len() != 4
                        || expected.len() != 4
                        || items.iter().zip(&expected).any(|(item, other)| !item.equivalent(other))
                        || !failures(&all).is_empty()
                    {
                        return Err(format!("{label}: the response did not assemble").into());
                    }
                    writeln!(log, "{label}: inert inside the raw-value key")?;
                }
            }
            Ok(())
        },
    );
}

/// The raw-value key cannot carry a document past the JSON depth and token
/// limits on any decode path, and is an ordinary key to every decoder.
/// Every event of every SSE fixture of the four wire formats and every JSON
/// fixture body is padded to exceed the depth limit (70 nested arrays) or a
/// token limit of 1,000 (2,003 tokens) — alone, each is refused — and then
/// placed in the string of a raw-value key. Assembled over HTTP/1.1 SSE,
/// HTTP/2 DATA frames (7 bytes each) and as a JSON body, the result decodes
/// no item, usage or conflict from the inner documents and equals, apart
/// from the raw bytes, the assembly of the same body with an ordinary key of
/// the same length.
#[test]
fn raw_value_key_cannot_carry_a_document_past_the_json_limits() {
    run_logged(
        "raw_value_key_cannot_carry_a_document_past_the_json_limits",
        |log| {
            let now = Instant::now();
            let formats: [FormatFixtures; 4] = [
                (
                    WireFormat::OpenAiChatCompletions,
                    &[
                        include_bytes!("fixtures/openai_chat_tools.sse"),
                        include_bytes!("fixtures/openai_chat_interleaved.sse"),
                    ],
                    include_bytes!("fixtures/openai_chat_tools.json"),
                ),
                (
                    WireFormat::OpenAiResponses,
                    &[
                        RESPONSES_SSE,
                        include_bytes!("fixtures/openai_responses_interleaved.sse"),
                    ],
                    include_bytes!("fixtures/openai_responses_tools.json"),
                ),
                (
                    WireFormat::AnthropicMessages,
                    &[
                        include_bytes!("fixtures/anthropic_messages_tools.sse"),
                        include_bytes!("fixtures/anthropic_messages_max_tokens.sse"),
                    ],
                    include_bytes!("fixtures/anthropic_messages_tools.json"),
                ),
                (
                    WireFormat::GeminiGenerateContent,
                    &[include_bytes!("fixtures/gemini_generate_content_tools.sse")],
                    include_bytes!("fixtures/gemini_generate_content_tools.json"),
                ),
            ];
            for over in [Over::Depth, Over::Tokens] {
                let limits = over.limits();
                let violation = over.violation();
                let filler = over.filler();
                for (format, sse_bodies, json_body) in formats {
                    for (n, body) in sse_bodies.iter().enumerate() {
                        let label = format!("{over:?} {format:?} SSE fixture {n}");
                        // Each padded event alone is over the limit.
                        let over_body = rewrite_sse(body, |payload| padded(payload, &filler));
                        let (events, _) =
                            assemble(format, Transport::Sse, limits, over_body.as_bytes(), now);
                        let decoded = frames(&events)
                            .iter()
                            .filter(|frame| {
                                frame.kind
                                    != FrameKind::Undecodable {
                                        reason: violation.to_string(),
                                    }
                                    && frame.kind != FrameKind::DoneSentinel
                            })
                            .count();
                        if decoded != 0 || frames(&events).len() < 4 {
                            return Err(format!("{label}: {decoded} padded events decoded").into());
                        }
                        let magic = rewrite_sse(body, |payload| {
                            wrapped(RAW_VALUE_KEY, &padded(payload, &filler))
                        });
                        let ordinary = rewrite_sse(body, |payload| {
                            wrapped(ORDINARY_KEY, &padded(payload, &filler))
                        });
                        let (magic_events, magic_finished) =
                            assemble(format, Transport::Sse, limits, magic.as_bytes(), now);
                        let (ordinary_events, _) =
                            assemble(format, Transport::Sse, limits, ordinary.as_bytes(), now);
                        if without_raw(&magic_events) != without_raw(&ordinary_events)
                            || item_or_usage_events(&magic_events) != 0
                            || !magic_finished
                        {
                            return Err(format!("{label}: {magic_events:?}").into());
                        }
                        // HTTP/2 DATA frames: the identical events.
                        let mut h2 = Http2ResponseSource::new(ItemAssembler::new(
                            format,
                            Transport::Sse,
                            limits,
                            ItemSelection::ALL,
                        ));
                        let mut h2_events = Vec::new();
                        for chunk in magic.as_bytes().chunks(7) {
                            h2_events.extend(h2.data(chunk, false, now)?);
                        }
                        h2_events.extend(h2.data(&[], true, now)?);
                        if h2_events != magic_events {
                            return Err(format!("{label}: HTTP/2 differs").into());
                        }
                        writeln!(
                            log,
                            "{label}: {} frames, nothing decoded from inside the key",
                            frames(&magic_events).len()
                        )?;
                    }
                    let label = format!("{over:?} {format:?} JSON body");
                    let body = std::str::from_utf8(json_body)?;
                    let over_body = padded(body, &filler);
                    let (events, _) =
                        assemble(format, Transport::Json, limits, over_body.as_bytes(), now);
                    let refused = matches!(events.as_slice(), [
                        AssemblyEvent::Frame(frame),
                        AssemblyEvent::StreamFailed(failed),
                    ] if frame.kind == (FrameKind::Undecodable { reason: violation.to_string() })
                        && failed.kind == StreamFailureKind::LimitExceeded(violation));
                    if !refused {
                        return Err(format!("{label}: the padded body {events:?}").into());
                    }
                    let magic = wrapped(RAW_VALUE_KEY, &over_body);
                    let ordinary = wrapped(ORDINARY_KEY, &over_body);
                    let (magic_events, _) =
                        assemble(format, Transport::Json, limits, magic.as_bytes(), now);
                    let (ordinary_events, _) =
                        assemble(format, Transport::Json, limits, ordinary.as_bytes(), now);
                    let json_body_frame = matches!(frames(&magic_events).as_slice(),
                        [frame] if frame.kind == FrameKind::JsonBody);
                    if without_raw(&magic_events) != without_raw(&ordinary_events)
                        || item_or_usage_events(&magic_events) != 0
                        || !json_body_frame
                    {
                        return Err(format!("{label}: {magic_events:?}").into());
                    }
                    writeln!(log, "{label}: nothing decoded from inside the key")?;
                }
            }
            Ok(())
        },
    );
}

/// A WebSocket terminal event over the depth or token limit that carries
/// the raw-value key (first, escaped, or nested) or a `Type` / `TYPE` key
/// beside its real `type` member still ends its response at exactly its
/// `type`: the verbatim `Undecodable` frame, the open call's typed
/// `LimitExceeded`, and the `UndecodedTerminal` naming that type. Each is
/// first checked to be a terminal event the decoder ends at, decoded,
/// within the limits.
#[test]
fn over_limit_terminal_event_with_unusual_keys_ends_its_response() {
    run_logged(
        "over_limit_terminal_event_with_unusual_keys_ends_its_response",
        |log| {
            let now = Instant::now();
            let events = sse_payloads(RESPONSES_SSE);
            for over in [Over::Depth, Over::Tokens] {
                let limits = over.limits();
                let violation = over.violation();
                let f = over.filler();
                let cases = [
                    (
                        "raw-value key first",
                        "error",
                        format!(r#"{{"{RAW_VALUE_KEY}":"1","type":"error","param":{f}}}"#),
                    ),
                    (
                        "escaped raw-value key first",
                        "response.failed",
                        format!(
                            r#"{{"$serde_json::private::Raw\u0056alue":"1","type":"response.failed","x":{f}}}"#
                        ),
                    ),
                    (
                        "raw-value key nested, wrapping malformed JSON",
                        "response.incomplete",
                        format!(
                            r#"{{"type":"response.incomplete","response":{{"{RAW_VALUE_KEY}":"{{"}},"x":{f}}}"#
                        ),
                    ),
                    (
                        "key TYPE after the terminal type",
                        "response.completed",
                        format!(
                            r#"{{"type":"response.completed","TYPE":"response.output_text.delta","x":{f}}}"#
                        ),
                    ),
                    (
                        "key Type after the terminal type, raw-value key not first",
                        "error",
                        format!(
                            r#"{{"type":"error","Type":"response.output_text.delta","e":{{"a":1,"{RAW_VALUE_KEY}":"x"}},"x":{f}}}"#
                        ),
                    ),
                ];
                for (name, event_type, terminal) in &cases {
                    let within = decoding_verdict(
                        MessageKind::Text,
                        terminal.as_bytes(),
                        unbounded_limits(),
                        now,
                    )?;
                    if within != (true, false) {
                        return Err(format!("{over:?} {name}: within the limits {within:?}").into());
                    }
                    for kind in [MessageKind::Text, MessageKind::Binary] {
                        let label = format!("{over:?} {name} {kind:?}");
                        let mut assembler = responses_assembler(Transport::WebSocket, limits);
                        for event in &events[..MID_FIRST_CALL] {
                            assembler.push_message(kind, event.as_bytes(), now);
                        }
                        let got = assembler.push_message(kind, terminal.as_bytes(), now);
                        let exact = match got.as_slice() {
                            [
                                AssemblyEvent::Frame(frame),
                                AssemblyEvent::ItemFailed(failure),
                                AssemblyEvent::UndecodedTerminal(end),
                            ] => {
                                frame.kind
                                    == (FrameKind::Undecodable {
                                        reason: violation.to_string(),
                                    })
                                    && &*frame.raw == terminal.as_bytes()
                                    && failure.kind == ItemFailureKind::LimitExceeded(violation)
                                    && is_first_call(failure, frame)
                                    && *end
                                        == UndecodedTerminal {
                                            frame: frame.id,
                                            event_type: (*event_type).to_owned(),
                                            response_id: Some(FIXTURE_RESPONSE_ID.to_owned()),
                                            cause: UndecodableCause::Limit(violation),
                                        }
                            }
                            _ => false,
                        };
                        if !exact || !assembler.is_finished() {
                            return Err(format!("{label}: {got:?}").into());
                        }
                        writeln!(log, "{label}: ended at {event_type}")?;
                    }
                }
            }
            Ok(())
        },
    );
}

/// Tool-argument documents, proposals and the serialized item types read
/// JSON as plain JSON too. Arguments whose text is a raw-value-key object
/// keep that object as their value (not the document in its string, which
/// here nests 100 deep and would escape the argument depth limit), also
/// through a complete Anthropic `tool_use` stream; they are not equivalent
/// to arguments holding the inner document. A proposal of such an object is
/// a JSON object, so it is accepted and stored as itself. `JsonArguments`
/// and `UsageReport` round-trip through serde_json unchanged.
#[test]
fn tool_arguments_and_proposals_read_the_raw_value_key_as_an_ordinary_key() {
    run_logged(
        "tool_arguments_and_proposals_read_the_raw_value_key_as_an_ordinary_key",
        |log| {
            let now = Instant::now();
            let deep = format!("{}0{}", "[".repeat(100), "]".repeat(100));
            let plain_object = |inner: &str| {
                let mut map = serde_json::Map::new();
                map.insert(RAW_VALUE_KEY.to_owned(), serde_json::Value::from(inner));
                serde_json::Value::Object(map)
            };
            let text = wrapped(RAW_VALUE_KEY, &deep);
            for carrier in [ArgumentCarrier::JsonString, ArgumentCarrier::JsonValue] {
                let arguments = JsonArguments::new(text.clone(), carrier);
                if arguments.value() != Some(&plain_object(&deep)) {
                    return Err(format!("{carrier:?}: value {:?}", arguments.value()).into());
                }
                let inner = JsonArguments::new(deep.clone(), carrier);
                if arguments.equivalent(&inner) || inner.equivalent(&arguments) {
                    return Err(format!("{carrier:?}: equivalent to the inner document").into());
                }
                let round_trip: JsonArguments =
                    serde_json::from_str(&serde_json::to_string(&arguments)?)?;
                if round_trip != arguments {
                    return Err(format!("{carrier:?}: round trip {round_trip:?}").into());
                }
            }
            // Malformed arguments have no value, and a serialized form
            // without one deserializes as none, as before.
            let malformed = JsonArguments::new("{\"a\":".to_owned(), ArgumentCarrier::JsonString);
            let round_trip: JsonArguments =
                serde_json::from_str(&serde_json::to_string(&malformed)?)?;
            let missing: JsonArguments =
                serde_json::from_str(r#"{"text":"{}","carrier":"json_string"}"#)?;
            if malformed.value().is_some() || round_trip != malformed || missing.value().is_some() {
                return Err(format!("no value: {round_trip:?} / {missing:?}").into());
            }
            let usage = UsageReport {
                frame: FrameId(3),
                provider_fields: plain_object("{\"input_tokens\":1}"),
                normalized: NormalizedUsage::default(),
            };
            let round_trip: UsageReport = serde_json::from_str(&serde_json::to_string(&usage)?)?;
            if round_trip != usage {
                return Err(format!("usage round trip {round_trip:?}").into());
            }
            // A complete Anthropic tool call whose input is that object.
            let partial = serde_json::Value::from(text.as_str()).to_string();
            let stream = [
                r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","content":[],"model":"m","stop_reason":null,"usage":{"input_tokens":1,"output_tokens":1}}}"#.to_owned(),
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"shell","input":{}}}"#.to_owned(),
                format!(r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"input_json_delta","partial_json":{partial}}}}}"#),
                r#"{"type":"content_block_stop","index":0}"#.to_owned(),
                r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}"#.to_owned(),
                r#"{"type":"message_stop"}"#.to_owned(),
            ];
            let body: String = stream.iter().map(|data| format!("data: {data}\n\n")).collect();
            let (events, _) = assemble(
                WireFormat::AnthropicMessages,
                Transport::Sse,
                AssemblyLimits::default(),
                body.as_bytes(),
                now,
            );
            let items = completed(&events);
            let input = match items.as_slice() {
                [item] => item.tool_call().map(|call| call.input.clone()),
                _ => None,
            };
            match input {
                Some(ToolInput::Json(arguments))
                    if arguments.text() == text
                        && arguments.value() == Some(&plain_object(&deep)) => {}
                other => return Err(format!("Anthropic tool call: {other:?} / {events:?}").into()),
            }
            if !failures(&events).is_empty() {
                return Err(format!("Anthropic tool call failed: {events:?}").into());
            }
            // The inner document as the input fails the depth limit.
            let inner_partial = serde_json::Value::from(deep.as_str()).to_string();
            let inner_body = body.replace(&partial, &inner_partial);
            let (inner_events, _) = assemble(
                WireFormat::AnthropicMessages,
                Transport::Sse,
                AssemblyLimits::default(),
                inner_body.as_bytes(),
                now,
            );
            let depth_failure = failures(&inner_events).iter().any(|kind| {
                matches!(kind, ItemFailureKind::LimitExceeded(violation)
                    if violation.limit == LimitKind::JsonDepth)
            });
            if !depth_failure || !completed(&inner_events).is_empty() {
                return Err(format!("the inner input: {inner_events:?}").into());
            }
            // Proposals.
            let original = Arc::new(LogicalItem {
                item_ref: ItemRef(0),
                format: WireFormat::OpenAiResponses,
                transport: Transport::Sse,
                identity: ItemIdentity {
                    response_id: Some("resp_1".to_owned()),
                    item_id: Some("fc_1".to_owned()),
                    call_id: Some("call_1".to_owned()),
                    position: ItemPosition::default(),
                },
                body: ItemBody::ToolCall(ToolCallItem {
                    name: "shell".to_owned(),
                    input: ToolInput::Json(JsonArguments::new(
                        "{}".to_owned(),
                        ArgumentCarrier::JsonString,
                    )),
                }),
                representations: Vec::new(),
                buffered_bytes: 0,
            });
            let rule = RuleRevision::new("plain", "rev-1");
            for inner in ["[1]", "\"x\"", deep.as_str()] {
                let proposed = wrapped(RAW_VALUE_KEY, inner);
                let mut tx = ItemTransaction::begin(
                    original.clone(),
                    DigestKey::new(KEY),
                    AssemblyLimits::default(),
                );
                let proposal = Proposal {
                    rule: rule.clone(),
                    input_revision: tx.candidate().revision,
                    precondition_digest: tx.candidate().digest,
                    replacement: Replacement::ToolArguments {
                        text: proposed.clone(),
                    },
                };
                let applied = tx.apply(StageOrdinal(0), std::slice::from_ref(&rule), proposal);
                let stored = match &*tx.candidate().body {
                    ItemBody::ToolCall(ToolCallItem {
                        input: ToolInput::Json(arguments),
                        ..
                    }) => arguments.clone(),
                    other => return Err(format!("candidate {other:?}").into()),
                };
                if !matches!(applied, Ok(Some(_)))
                    || stored.text() != proposed
                    || stored.value() != Some(&plain_object(inner))
                {
                    return Err(format!("proposal around {inner}: {applied:?} {stored:?}").into());
                }
            }
            writeln!(log, "arguments, proposals and round trips are plain JSON")?;
            Ok(())
        },
    );
}
