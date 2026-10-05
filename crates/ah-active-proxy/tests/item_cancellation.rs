// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Active Proxy M2c verification: downstream disconnect and upstream
//! cancellation propagated through the item transaction.
//!
//! `specs/Active-Proxy.md` §"V1 subprocess model" defines `item/cancel` as a
//! "best-effort cancellation notification for a disconnected or cancelled
//! provider response", and the ADR ("Composition and failure
//! consequences") lists cancellation among the failures that roll back the
//! entire item or block it under an explicitly authorized policy, "an
//! earlier mutation is never partially kept". Every test here drives the
//! real assembler, [`DecisionPipeline::evaluate_cancellable`] and
//! [`ResponseRewriter`] the way the proxy will, and asserts after each
//! cancellation that:
//!
//! * no released frame carries a transformed representation of an item
//!   whose correction did not commit completely before the cancellation —
//!   every such frame is the identical provider allocation, and every
//!   rewritten frame is byte-identical to the same frame of the
//!   uncancelled corrected run;
//! * the state is consistent: decisions, stage records, the rewriter's held
//!   and discarded frames, and the `item/cancel` notices are exactly the
//!   ones the cancellation point implies;
//! * nothing leaks: every plugin future was dropped, every plugin whose
//!   request was abandoned received exactly one notice, and no evaluation
//!   is still registered on the response's [`CancelSignal`].

use std::collections::HashMap;
use std::error::Error;
use std::fs::File;
use std::future::Future;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_active_proxy::{
    AbortCause, AssemblyEvent, AssemblyLimits, CancelNotice, CancelSignal, CandidateRevision,
    CorrectionPlugin, DecisionKind, DecisionPipeline, DigestKey, Disposition, EvaluationRequest,
    FrameId, FrameRecord, HostFailure, Http2End, Http2Frame, Http2ResponseSink,
    Http2ResponseSource, ItemAssembler, ItemBody, ItemDecision, ItemFailureKind, ItemRef,
    ItemSelection, LogicalItem, MessageKind, PipelineMode, PipelineOutcome, PipelineStage,
    PluginFuture, Proposal, ReleasedFrame, Replacement, ResponseRewriter, RuleRevision,
    StageDecision, StageOrdinal, StageResult, ToolInput, Transport, WireFormat,
};
use ah_domain_types::active_proxy::FallbackPolicy;

type TestResult = Result<(), Box<dyn Error>>;

// ----------------------------------------------------------------- fixtures

/// One response: an HTTP body (JSON or SSE, over HTTP/1.1 or HTTP/2) or a
/// WebSocket response (one event per text message).
#[derive(Clone)]
struct Body {
    name: String,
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
            name: $name.to_owned(),
            format: WireFormat::$format,
            transport: Transport::$transport,
            input: include_bytes!(concat!("fixtures/", $name)).to_vec(),
        }
    };
}

/// Every streamed fixture plus the JSON bodies.
fn corpus() -> Vec<Body> {
    let mut gemini = body!(
        "gemini_generate_content_tools.sse",
        GeminiGenerateContent,
        Sse
    );
    gemini.input = crlf(&gemini.input);
    vec![
        body!("openai_chat_tools.sse", OpenAiChatCompletions, Sse),
        body!("openai_chat_interleaved.sse", OpenAiChatCompletions, Sse),
        body!("openai_responses_tools.sse", OpenAiResponses, Sse),
        body!("openai_responses_interleaved.sse", OpenAiResponses, Sse),
        body!("anthropic_messages_tools.sse", AnthropicMessages, Sse),
        gemini,
        body!("openai_responses_tools.json", OpenAiResponses, Json),
        body!("anthropic_messages_tools.json", AnthropicMessages, Json),
    ]
}

/// The `data` payload of every SSE block: the events of the same response
/// over WebSocket.
fn sse_payloads(input: &[u8]) -> Vec<Vec<u8>> {
    let text = String::from_utf8(input.to_vec()).expect("UTF-8 fixture");
    text.split("\n\n")
        .filter_map(|block| block.lines().find_map(|line| line.strip_prefix("data: ")))
        .map(|data| data.as_bytes().to_vec())
        .collect()
}

// ----------------------------------------------------------------- plugins

const KEY: [u8; 32] = [0x5a; 32];

fn rule(id: &str) -> RuleRevision {
    RuleRevision::new(id, "rev-1")
}

/// The replacement a tagged stage proposes: a leading `ah_<tag>` member, or
/// a trailing tagged line.
fn replacement_for(body: &ItemBody, tag: &str) -> Replacement {
    match body {
        ItemBody::ToolCall(call) => match &call.input {
            ToolInput::Json(arguments) => {
                let inner = arguments.text().trim().strip_prefix('{').unwrap_or("}");
                let member = format!("\"ah_{tag}\":\"{tag} ✓\"");
                let text = if inner.trim() == "}" {
                    format!("{{{member}}}")
                } else {
                    format!("{{{member},{inner}")
                };
                Replacement::ToolArguments { text }
            }
            ToolInput::Freeform { text } => Replacement::ToolFreeform {
                text: format!("{text}*** {tag}\n"),
            },
        },
        ItemBody::Text(item) => Replacement::Text {
            text: format!("{} [{tag}]", item.text),
        },
    }
}

/// Counts plugin futures that are alive, for the leak check.
#[derive(Default)]
struct Probe {
    live: AtomicIsize,
}

/// Held by every plugin future: counts it out of the probe and logs its
/// drop in its stage's event order.
struct LiveGuard(Arc<Probe>, Arc<Mutex<Vec<&'static str>>>);

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::SeqCst);
        self.1.lock().expect("order").push("drop");
    }
}

/// When a stage's future becomes ready.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pace {
    /// After this many pending polls (each pending poll does not wake: the
    /// caller decides when to poll again).
    After(usize),
    /// Never: the stage only ends by cancellation.
    Never,
}

/// A correcting stage whose decision is ready after a set number of polls,
/// and which records every `item/cancel` notice. With `fire`, its future
/// fires the response's cancel signal in the poll that returns its
/// decision (a cancellation arriving from another task mid-poll).
struct Staged {
    tag: &'static str,
    pace: Pace,
    probe: Arc<Probe>,
    fire: Option<(CancelSignal, AbortCause)>,
    evaluated: AtomicUsize,
    notices: Mutex<Vec<CancelNotice>>,
    /// Future drops and notices, in the order they happened.
    order: Arc<Mutex<Vec<&'static str>>>,
}

impl Staged {
    fn new(tag: &'static str, pace: Pace, probe: &Arc<Probe>) -> Arc<Self> {
        Arc::new(Self {
            tag,
            pace,
            probe: probe.clone(),
            fire: None,
            evaluated: AtomicUsize::new(0),
            notices: Mutex::new(Vec::new()),
            order: Arc::default(),
        })
    }

    fn notices(&self) -> Vec<CancelNotice> {
        self.notices.lock().expect("notices").clone()
    }

    fn order(&self) -> Vec<&'static str> {
        self.order.lock().expect("order").clone()
    }
}

struct StagedFuture {
    remaining: Option<usize>,
    decision: Option<StageDecision>,
    fire: Option<(CancelSignal, AbortCause)>,
    _live: LiveGuard,
}

impl Future for StagedFuture {
    type Output = StageDecision;

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<StageDecision> {
        match self.remaining {
            Some(0) => {
                if let Some((signal, cause)) = &self.fire {
                    signal.cancel(*cause);
                }
                Poll::Ready(self.decision.take().expect("polled after completion"))
            }
            Some(left) => {
                self.remaining = Some(left - 1);
                Poll::Pending
            }
            None => Poll::Pending,
        }
    }
}

impl CorrectionPlugin for Staged {
    fn evaluate(&self, request: EvaluationRequest) -> PluginFuture<'_> {
        self.evaluated.fetch_add(1, Ordering::SeqCst);
        self.probe.live.fetch_add(1, Ordering::SeqCst);
        let decision = StageDecision::Proposal(Proposal {
            rule: rule(self.tag),
            input_revision: request.candidate.revision,
            precondition_digest: request.candidate.digest,
            replacement: replacement_for(&request.candidate.body, self.tag),
        });
        Box::pin(StagedFuture {
            remaining: match self.pace {
                Pace::After(polls) => Some(polls),
                Pace::Never => None,
            },
            decision: Some(decision),
            fire: self.fire.clone(),
            _live: LiveGuard(self.probe.clone(), self.order.clone()),
        })
    }

    fn cancel(&self, notice: &CancelNotice) {
        self.notices.lock().expect("notices").push(notice.clone());
        self.order.lock().expect("order").push("notice");
    }
}

fn pipeline(
    mode: PipelineMode,
    policy: FallbackPolicy,
    stages: &[Arc<Staged>],
) -> DecisionPipeline {
    pipeline_with(mode, policy, policy, stages)
}

/// A pipeline whose own (host) failure policy differs from its stages'.
fn pipeline_with(
    mode: PipelineMode,
    pipeline_policy: FallbackPolicy,
    stage_policy: FallbackPolicy,
    stages: &[Arc<Staged>],
) -> DecisionPipeline {
    DecisionPipeline::new(
        "cancel-test-rev",
        mode,
        pipeline_policy,
        DigestKey::new(KEY),
        AssemblyLimits::default(),
        stages
            .iter()
            .map(|stage| PipelineStage {
                plugin: stage.clone(),
                rules: vec![rule(stage.tag)],
                failure_policy: stage_policy,
            })
            .collect(),
    )
}

/// The mode and policy combinations: `correct` with pass-through, `enforce`
/// with block, and `observe` (which always forwards the original).
const MODES: [(PipelineMode, FallbackPolicy); 3] = [
    (PipelineMode::Correct, FallbackPolicy::Passthrough),
    (PipelineMode::Enforce, FallbackPolicy::Block),
    (PipelineMode::Observe, FallbackPolicy::Block),
];

const CAUSES: [AbortCause; 2] = [
    AbortCause::UpstreamCancelled,
    AbortCause::DownstreamDisconnect,
];

// ------------------------------------------------------------------ polling

struct CountingWaker(AtomicUsize);

impl Wake for CountingWaker {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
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
    let mut future = std::pin::pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        std::thread::park();
    }
}

// ------------------------------------------------------------------ helpers

fn assemble(body: &Body) -> (Vec<FrameRecord>, Vec<Arc<LogicalItem>>) {
    let now = Instant::now();
    let mut assembler = ItemAssembler::new(
        body.format,
        body.transport,
        AssemblyLimits::default(),
        ItemSelection::ALL,
    );
    let mut events = match body.transport {
        Transport::WebSocket => sse_payloads(&body.input)
            .iter()
            .flat_map(|payload| assembler.push_message(MessageKind::Text, payload, now))
            .collect(),
        _ => assembler.push(&body.input, now),
    };
    events.extend(assembler.finish(now));
    let mut frames = Vec::new();
    let mut items = Vec::new();
    for event in events {
        match &event {
            AssemblyEvent::Frame(frame) => frames.push(frame.clone()),
            AssemblyEvent::ItemCompleted(item) => items.push(item.clone()),
            AssemblyEvent::ItemFailed(_)
            | AssemblyEvent::RepresentationConflict { .. }
            | AssemblyEvent::StreamFailed(_)
            | AssemblyEvent::UndecodedTerminal(_) => panic!("{}: unexpected {event:?}", body.name),
            AssemblyEvent::Lifecycle(_) | AssemblyEvent::Usage(_) => {}
        }
    }
    (frames, items)
}

/// Every released frame of an item without a complete committed correction
/// is the identical provider allocation; every rewritten frame belongs to a
/// committed item and equals `corrected[id]`, the same frame of the
/// uncancelled corrected run.
fn assert_no_partial_transform(
    name: &str,
    frames: &[FrameRecord],
    released: &[ReleasedFrame],
    committed: &[ItemRef],
    corrected: &HashMap<FrameId, Arc<[u8]>>,
) -> TestResult {
    let by_id: HashMap<FrameId, &FrameRecord> = frames.iter().map(|f| (f.id, f)).collect();
    let mut last = None;
    for frame in released {
        if last.is_some_and(|last| frame.id <= last) {
            return Err(format!("{name}: {} released out of order or twice", frame.id).into());
        }
        last = Some(frame.id);
        let raw = by_id.get(&frame.id).ok_or("released a frame never admitted")?;
        let touches_committed = raw.carries.iter().any(|c| committed.contains(&c.item));
        if frame.rewritten {
            if !touches_committed {
                return Err(format!(
                    "{name}: {} rewritten although no item it carries committed",
                    frame.id
                )
                .into());
            }
            if corrected.get(&frame.id).map(|b| &b[..]) != Some(&frame.bytes[..]) {
                return Err(format!(
                    "{name}: {} differs from the complete corrected frame",
                    frame.id
                )
                .into());
            }
        } else if !Arc::ptr_eq(&frame.bytes, &raw.raw) {
            return Err(format!("{name}: {} is not the provider allocation", frame.id).into());
        }
    }
    Ok(())
}

/// Released frames of the uncancelled run of `body` in which `target` alone
/// is corrected by the same three stages (every other item is released
/// unmodified, as in the cancellation runs).
fn corrected_frames(body: &Body, target: ItemRef) -> HashMap<FrameId, Arc<[u8]>> {
    let probe = Arc::new(Probe::default());
    let stages: Vec<Arc<Staged>> = ["zqa", "zqb", "zqc"]
        .into_iter()
        .map(|tag| Staged::new(tag, Pace::After(0), &probe))
        .collect();
    let pipeline = pipeline(PipelineMode::Correct, FallbackPolicy::Passthrough, &stages);
    let (frames, items) = assemble(body);
    let mut rewriter = ResponseRewriter::new();
    let mut released = Vec::new();
    for frame in frames {
        released.extend(rewriter.admit(frame));
    }
    for item in items {
        if item.item_ref != target {
            released.extend(rewriter.release_unmodified(item.item_ref));
            continue;
        }
        let (decision, out) = rewriter.settle(block_on(pipeline.evaluate(item)));
        assert_eq!(
            decision.disposition,
            Disposition::Corrected,
            "{}",
            body.name
        );
        released.extend(out);
    }
    released.into_iter().map(|f| (f.id, f.bytes)).collect()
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

/// Where an evaluation of three stages with these pending-poll counts is
/// when the signal fires before poll `point`: `None` before any stage
/// started, `Some(stage)` while that stage is pending; `point` past the
/// last pending poll is after the evaluation finished.
fn in_flight(delays: &[usize; 3], point: usize) -> Option<usize> {
    if point == 0 {
        return None;
    }
    let mut start = 0;
    for (stage, &delay) in delays.iter().enumerate() {
        if point <= start + delay {
            return Some(stage);
        }
        start += delay;
    }
    None
}

/// Cancel a three-stage evaluation at every await point — before any stage
/// starts, at every pending poll of every stage, at a stage boundary inside
/// one poll, and after the evaluation finished — for both causes under
/// every mode, and by dropping the evaluation future; then settle it in a
/// response whose every frame is withheld. No partial transformed byte is
/// ever released, every record and notice is exact, and nothing leaks.
#[test]
fn test_cancellation_at_every_await_point_releases_no_partial_correction() {
    run_logged(
        "test_cancellation_at_every_await_point_releases_no_partial_correction",
        |log| {
            let body = body!("openai_responses_tools.sse", OpenAiResponses, Sse);
            let (frames, items) = assemble(&body);
            let target = items
                .iter()
                .find(|item| item.tool_call().is_some())
                .ok_or("no tool call")?
                .clone();
            let corrected = corrected_frames(&body, target.item_ref);
            let mut runs = 0;
            for delays in [[0, 0, 0], [2, 0, 3], [1, 2, 1]] {
                let total: usize = delays.iter().sum();
                for point in 0..=total + 1 {
                    for cause in CAUSES {
                        for (mode, policy) in MODES {
                            for host_disconnects in [false, true] {
                                cancel_once(
                                    &frames,
                                    &items,
                                    &target,
                                    &corrected,
                                    (delays, point, cause, mode, policy, host_disconnects),
                                )?;
                                runs += 1;
                            }
                        }
                    }
                }
            }
            // A cancellation that arrives while a stage's decision is being
            // returned: that stage is used, the next stage never starts. (A
            // cancellation during the last stage's final poll arrives after
            // the evaluation, the `point > total` case above.)
            for firing in 0..2 {
                for cause in CAUSES {
                    fire_mid_poll(&target, firing, cause)?;
                    runs += 1;
                }
            }
            // Which failure policy an upstream cancellation follows.
            for (pipeline_policy, stage_policy) in [
                (FallbackPolicy::Passthrough, FallbackPolicy::Block),
                (FallbackPolicy::Block, FallbackPolicy::Passthrough),
            ] {
                for point in [0, 1] {
                    policy_at(&target, pipeline_policy, stage_policy, point)?;
                    runs += 1;
                }
            }
            // Dropping the evaluation future at every await point.
            let delays = [1, 2, 1];
            for point in 0..=delays.iter().sum::<usize>() {
                drop_at(&body, &frames, &items, &target, delays, point)?;
                runs += 1;
            }
            writeln!(log, "{runs} cancellation points checked")?;
            Ok(())
        },
    );
}

type Point = (
    [usize; 3],
    usize,
    AbortCause,
    PipelineMode,
    FallbackPolicy,
    bool,
);

fn cancel_once(
    frames: &[FrameRecord],
    items: &[Arc<LogicalItem>],
    target: &Arc<LogicalItem>,
    corrected: &HashMap<FrameId, Arc<[u8]>>,
    (delays, point, cause, mode, policy, host_disconnects): Point,
) -> TestResult {
    let label = format!(
        "{delays:?}@{point} {cause:?} {mode:?}/{policy:?} host-disconnect={host_disconnects}"
    );
    let probe = Arc::new(Probe::default());
    let stages: Vec<Arc<Staged>> = ["zqa", "zqb", "zqc"]
        .into_iter()
        .zip(delays)
        .map(|(tag, delay)| Staged::new(tag, Pace::After(delay), &probe))
        .collect();
    let pipeline = pipeline(mode, policy, &stages);
    let signal = CancelSignal::new();

    // Every frame is withheld; every other item is released unmodified.
    let mut rewriter = ResponseRewriter::new();
    let mut released = Vec::new();
    for frame in frames {
        released.extend(rewriter.admit(frame.clone()));
    }
    for item in items.iter().filter(|item| item.item_ref != target.item_ref) {
        released.extend(rewriter.release_unmodified(item.item_ref));
    }
    let before_settle = released.len();

    // Poll the evaluation, firing the signal before poll `point`.
    let counter = Arc::new(CountingWaker(AtomicUsize::new(0)));
    let waker = Waker::from(counter.clone());
    let mut cx = Context::from_waker(&waker);
    let mut evaluation = Box::pin(pipeline.evaluate_cancellable(target.clone(), &signal));
    let mut polls = 0;
    let mut woken_by_cancel = None;
    let outcome: PipelineOutcome = loop {
        if polls == point {
            let before = counter.0.load(Ordering::SeqCst);
            signal.cancel(cause);
            woken_by_cancel = Some(counter.0.load(Ordering::SeqCst) - before);
            if cause == AbortCause::DownstreamDisconnect && host_disconnects {
                rewriter.disconnect();
            }
        }
        polls += 1;
        if let Poll::Ready(outcome) = evaluation.as_mut().poll(&mut cx) {
            break outcome;
        }
        if polls > 64 {
            return Err(format!("{label}: the evaluation does not finish").into());
        }
    };
    // The evaluation finished: every plugin future is dropped and nothing
    // is registered on the signal, before the outer future is even dropped.
    if probe.live.load(Ordering::SeqCst) != 0 || signal.watchers() != 0 {
        return Err(format!("{label}: a plugin future or a signal registration leaked").into());
    }
    drop(evaluation);

    let flight = in_flight(&delays, point);
    let cancelled = point <= delays.iter().sum::<usize>();
    // Records and notices.
    if outcome.cancelled() != cancelled.then_some(cause) {
        return Err(format!("{label}: outcome cause {:?}", outcome.cancelled()).into());
    }
    let started = match (cancelled, flight) {
        (false, _) => 3,
        (true, None) => 0,
        (true, Some(stage)) => stage + 1,
    };
    let records = outcome.stages();
    if records.len() != started {
        return Err(format!("{label}: {} stage records", records.len()).into());
    }
    for (index, record) in records.iter().enumerate() {
        let expected_cancelled = cancelled && Some(index) == flight;
        let ok = match &record.result {
            StageResult::Cancelled { cause: c } => expected_cancelled && *c == cause,
            StageResult::Applied(applied) => {
                !expected_cancelled && applied.input_revision == CandidateRevision(index as u32)
            }
            _ => false,
        };
        if !ok || record.stage != StageOrdinal(index as u32) {
            return Err(format!("{label}: stage {index} recorded {record:?}").into());
        }
    }
    for (index, stage) in stages.iter().enumerate() {
        let evaluated = stage.evaluated.load(Ordering::SeqCst);
        if evaluated != usize::from(index < started) {
            return Err(format!("{label}: stage {index} evaluated {evaluated} times").into());
        }
        let notices = stage.notices();
        let expected = usize::from(cancelled && Some(index) == flight);
        // The abandoned future is dropped before its plugin is notified.
        let order: &[&str] = match (evaluated, expected) {
            (0, _) => &[],
            (_, 0) => &["drop"],
            _ => &["drop", "notice"],
        };
        if stage.order() != order {
            return Err(format!("{label}: stage {index} event order {:?}", stage.order()).into());
        }
        if notices.len() != expected
            || notices.iter().any(|n| {
                n.cause != Some(cause)
                    || n.stage != StageOrdinal(index as u32)
                    || n.input_revision != CandidateRevision(index as u32)
                    || &*n.pipeline_revision != "cancel-test-rev"
            })
        {
            return Err(format!("{label}: stage {index} notices {notices:?}").into());
        }
    }
    // The pending evaluation's waker was woken exactly once by the signal.
    let expected_wakes = usize::from(cancelled && flight.is_some());
    if woken_by_cancel.is_some_and(|wakes| wakes != expected_wakes) {
        return Err(format!("{label}: cancel woke {woken_by_cancel:?}").into());
    }

    if cause == AbortCause::DownstreamDisconnect && !cancelled {
        // The client left after the evaluation finished: the host
        // disconnects the response itself.
        rewriter.disconnect();
    }
    let (decision, out) = rewriter.settle(outcome);
    let target_frames: Vec<FrameId> = frames
        .iter()
        .filter(|f| f.carries.iter().any(|c| c.item == target.item_ref))
        .map(|f| f.id)
        .collect();
    let committed: Vec<ItemRef> = decision.correction.iter().map(|_| decision.item).collect();
    released.extend(out);
    assert_no_partial_transform(&label, frames, &released, &committed, corrected)?;
    check_disposition(&label, &decision, cause, cancelled, mode, policy)?;
    let released_target = released.iter().filter(|f| target_frames.contains(&f.id)).count();
    match decision.disposition {
        Disposition::Original | Disposition::Corrected => {
            if released.len() != frames.len() || rewriter.held_frames() != 0 {
                return Err(format!("{label}: not every frame was released").into());
            }
            let rewritten = released.iter().any(|f| f.rewritten);
            if rewritten != (decision.disposition == Disposition::Corrected) {
                return Err(format!("{label}: rewritten frames for {decision:?}").into());
            }
        }
        Disposition::Blocked => {
            if released_target != 0 || rewriter.held_frames() == 0 {
                return Err(format!("{label}: a blocked item was released").into());
            }
        }
        Disposition::Discarded => {
            if released.len() != before_settle
                || released_target != 0
                || !rewriter.is_disconnected()
                || rewriter.held_frames() != 0
                || rewriter.discarded_frames() != frames.len() - before_settle
            {
                return Err(format!("{label}: a disconnected response released frames").into());
            }
        }
    }
    Ok(())
}

/// The decision a cancellation implies: a downstream disconnect discards;
/// an upstream cancellation rolls back under the stage policy (`observe`
/// always forwards the original); an evaluation that finished first
/// settles normally.
fn check_disposition(
    label: &str,
    decision: &ItemDecision,
    cause: AbortCause,
    cancelled: bool,
    mode: PipelineMode,
    policy: FallbackPolicy,
) -> TestResult {
    let (kind, disposition, failure) = match (cause, cancelled) {
        (AbortCause::DownstreamDisconnect, _) => (
            DecisionKind::EngineError,
            Disposition::Discarded,
            Some(HostFailure::Cancelled(AbortCause::DownstreamDisconnect)),
        ),
        (AbortCause::UpstreamCancelled, true) => {
            let blocked = mode != PipelineMode::Observe && policy == FallbackPolicy::Block;
            (
                DecisionKind::EngineError,
                if blocked {
                    Disposition::Blocked
                } else {
                    Disposition::Original
                },
                Some(HostFailure::Cancelled(AbortCause::UpstreamCancelled)),
            )
        }
        (AbortCause::UpstreamCancelled, false) if mode == PipelineMode::Observe => {
            (DecisionKind::WouldCorrect, Disposition::Original, None)
        }
        (AbortCause::UpstreamCancelled, false) => {
            (DecisionKind::Corrected, Disposition::Corrected, None)
        }
    };
    let delivered_ok = match disposition {
        Disposition::Original => decision.delivered_digest == Some(decision.original_digest),
        Disposition::Corrected => {
            decision.delivered_digest.is_some()
                && decision.delivered_digest != Some(decision.original_digest)
        }
        Disposition::Blocked | Disposition::Discarded => decision.delivered_digest.is_none(),
    };
    if decision.kind != kind
        || decision.disposition != disposition
        || decision.host_failure != failure
        || decision.correction.is_some() != (disposition == Disposition::Corrected)
        || !delivered_ok
    {
        return Err(format!("{label}: decision {decision:#?}").into());
    }
    Ok(())
}

/// An upstream cancellation inside a stage follows that stage's failure
/// policy; one before any stage started follows the pipeline's own policy.
fn policy_at(
    target: &Arc<LogicalItem>,
    pipeline_policy: FallbackPolicy,
    stage_policy: FallbackPolicy,
    point: usize,
) -> TestResult {
    let label = format!("pipeline {pipeline_policy:?} stage {stage_policy:?} @{point}");
    let probe = Arc::new(Probe::default());
    let stages = [Staged::new("zqa", Pace::After(2), &probe)];
    let pipeline = pipeline_with(
        PipelineMode::Enforce,
        pipeline_policy,
        stage_policy,
        &stages,
    );
    let signal = CancelSignal::new();
    let waker = Waker::from(Arc::new(CountingWaker(AtomicUsize::new(0))));
    let mut cx = Context::from_waker(&waker);
    let mut evaluation = Box::pin(pipeline.evaluate_cancellable(target.clone(), &signal));
    let mut polls = 0;
    let outcome = loop {
        if polls == point {
            signal.cancel(AbortCause::UpstreamCancelled);
        }
        polls += 1;
        if let Poll::Ready(outcome) = evaluation.as_mut().poll(&mut cx) {
            break outcome;
        }
    };
    let governing = if point == 0 {
        pipeline_policy
    } else {
        stage_policy
    };
    let (decision, _) = ResponseRewriter::new().settle(outcome);
    let expected = match governing {
        FallbackPolicy::Block => Disposition::Blocked,
        _ => Disposition::Original,
    };
    if decision.disposition != expected {
        return Err(format!("{label}: {decision:?}").into());
    }
    Ok(())
}

/// Stage `firing` fires the signal in the poll that returns its decision:
/// its decision is used, no later stage starts, and no plugin is notified.
fn fire_mid_poll(target: &Arc<LogicalItem>, firing: usize, cause: AbortCause) -> TestResult {
    let label = format!("fire at stage {firing} {cause:?}");
    let probe = Arc::new(Probe::default());
    let signal = CancelSignal::new();
    let stages: Vec<Arc<Staged>> = ["zqa", "zqb", "zqc"]
        .into_iter()
        .enumerate()
        .map(|(index, tag)| {
            let mut stage = Staged {
                tag,
                pace: Pace::After(1),
                probe: probe.clone(),
                fire: None,
                evaluated: AtomicUsize::new(0),
                notices: Mutex::new(Vec::new()),
                order: Arc::default(),
            };
            if index == firing {
                stage.fire = Some((signal.clone(), cause));
            }
            Arc::new(stage)
        })
        .collect();
    let pipeline = pipeline(PipelineMode::Correct, FallbackPolicy::Passthrough, &stages);
    // A thread-parking executor: the pending stages here do not wake, so
    // poll by hand.
    let counter = Arc::new(CountingWaker(AtomicUsize::new(0)));
    let waker = Waker::from(counter);
    let mut cx = Context::from_waker(&waker);
    let mut evaluation = Box::pin(pipeline.evaluate_cancellable(target.clone(), &signal));
    let outcome = loop {
        if let Poll::Ready(outcome) = evaluation.as_mut().poll(&mut cx) {
            break outcome;
        }
    };
    drop(evaluation);
    let applied = outcome.stages().iter().all(|r| matches!(r.result, StageResult::Applied(_)));
    let notified: usize = stages.iter().map(|s| s.notices().len()).sum();
    let evaluated: Vec<usize> = stages.iter().map(|s| s.evaluated.load(Ordering::SeqCst)).collect();
    let expected_evaluated: Vec<usize> = (0..3).map(|i| usize::from(i <= firing)).collect();
    if outcome.cancelled() != Some(cause)
        || outcome.stages().len() != firing + 1
        || !applied
        || notified != 0
        || evaluated != expected_evaluated
        || probe.live.load(Ordering::SeqCst) != 0
        || signal.watchers() != 0
    {
        return Err(format!(
            "{label}: {:?} stages {:?} evaluated {evaluated:?} notified {notified}",
            outcome.cancelled(),
            outcome.stages()
        )
        .into());
    }
    let mut rewriter = ResponseRewriter::new();
    let (decision, released) = rewriter.settle(outcome);
    let expected = match cause {
        AbortCause::UpstreamCancelled => Disposition::Original,
        AbortCause::DownstreamDisconnect => Disposition::Discarded,
    };
    if decision.disposition != expected || decision.correction.is_some() || !released.is_empty() {
        return Err(format!("{label}: {decision:?}").into());
    }
    Ok(())
}

/// Dropping the (non-cancellable) evaluation future after `point` polls:
/// the in-flight stage is dropped and notified with no cause, and the host
/// then releases the item unmodified.
fn drop_at(
    body: &Body,
    frames: &[FrameRecord],
    items: &[Arc<LogicalItem>],
    target: &Arc<LogicalItem>,
    delays: [usize; 3],
    point: usize,
) -> TestResult {
    let label = format!("drop {delays:?}@{point}");
    let probe = Arc::new(Probe::default());
    let stages: Vec<Arc<Staged>> = ["zqa", "zqb", "zqc"]
        .into_iter()
        .zip(delays)
        .map(|(tag, delay)| Staged::new(tag, Pace::After(delay), &probe))
        .collect();
    let pipeline = pipeline(PipelineMode::Correct, FallbackPolicy::Passthrough, &stages);
    let counter = Arc::new(CountingWaker(AtomicUsize::new(0)));
    let waker = Waker::from(counter);
    let mut cx = Context::from_waker(&waker);
    let mut evaluation = Box::pin(pipeline.evaluate(target.clone()));
    for _ in 0..point {
        if evaluation.as_mut().poll(&mut cx).is_ready() {
            return Err(format!("{label}: finished early").into());
        }
    }
    drop(evaluation);
    let flight = in_flight(&delays, point);
    for (index, stage) in stages.iter().enumerate() {
        let notices = stage.notices();
        let expected = usize::from(Some(index) == flight);
        if notices.len() != expected || notices.iter().any(|n| n.cause.is_some()) {
            return Err(format!("{label}: stage {index} notices {notices:?}").into());
        }
    }
    if probe.live.load(Ordering::SeqCst) != 0 {
        return Err(format!("{label}: a plugin future leaked").into());
    }
    let mut rewriter = ResponseRewriter::new();
    let mut released = Vec::new();
    for frame in frames {
        released.extend(rewriter.admit(frame.clone()));
    }
    for item in items {
        released.extend(rewriter.release_unmodified(item.item_ref));
    }
    let output: Vec<u8> = released.iter().flat_map(|f| f.bytes.iter().copied()).collect();
    if output != body.input || released.iter().any(|f| f.rewritten) {
        return Err(format!("{label}: the dropped item was not released unmodified").into());
    }
    Ok(())
}

/// An evaluation blocked on another thread (its stage never becomes ready
/// and never wakes) returns promptly once the signal fires: the signal's
/// waker unparks the executor, the stage is dropped and notified, and the
/// thread ends — no task outlives the response.
#[test]
fn cancel_wakes_an_evaluation_blocked_on_another_thread() {
    run_logged(
        "cancel_wakes_an_evaluation_blocked_on_another_thread",
        |log| {
            let body = body!("anthropic_messages_tools.sse", AnthropicMessages, Sse);
            let (_, items) = assemble(&body);
            for cause in CAUSES {
                let probe = Arc::new(Probe::default());
                let stages = [
                    Staged::new("zqa", Pace::After(0), &probe),
                    Staged::new("zqb", Pace::Never, &probe),
                    Staged::new("zqc", Pace::After(0), &probe),
                ];
                let pipeline = Arc::new(pipeline(
                    PipelineMode::Correct,
                    FallbackPolicy::Passthrough,
                    &stages,
                ));
                let signal = CancelSignal::new();
                let (done, finished) = mpsc::channel();
                let mut workers = Vec::new();
                for item in &items {
                    let pipeline = pipeline.clone();
                    let signal = signal.clone();
                    let item = item.clone();
                    let done = done.clone();
                    workers.push(std::thread::spawn(move || {
                        let outcome = block_on(pipeline.evaluate_cancellable(item, &signal));
                        let _ = done.send(outcome.cancelled());
                    }));
                }
                // Every evaluation is parked on the never-ready stage.
                let started = Instant::now();
                while signal.watchers() != items.len()
                    || stages[1].evaluated.load(Ordering::SeqCst) != items.len()
                {
                    if started.elapsed() > Duration::from_secs(30) {
                        return Err("evaluations did not reach the pending stage".into());
                    }
                    std::thread::yield_now();
                }
                if finished.try_recv().is_ok() {
                    return Err("an evaluation finished without cancellation".into());
                }
                assert!(signal.cancel(cause));
                for _ in &items {
                    let got = finished
                        .recv_timeout(Duration::from_secs(30))
                        .map_err(|_| "a cancelled evaluation did not return")?;
                    if got != Some(cause) {
                        return Err(format!("evaluation ended with {got:?}").into());
                    }
                }
                for worker in workers {
                    worker.join().map_err(|_| "evaluation thread panicked")?;
                }
                let notices = stages[1].notices();
                if probe.live.load(Ordering::SeqCst) != 0
                    || signal.watchers() != 0
                    || notices.len() != items.len()
                    || notices.iter().any(|n| n.cause != Some(cause))
                    || !stages[0].notices().is_empty()
                    || stages[2].evaluated.load(Ordering::SeqCst) != 0
                {
                    return Err(format!("{cause:?}: leaked or wrong notices {notices:?}").into());
                }
                writeln!(
                    log,
                    "{cause:?}: {} parked evaluations cancelled",
                    items.len()
                )?;
            }
            Ok(())
        },
    );
}

// ----------------------------------------------------- response-level host

/// What carries the response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Carrier {
    /// The body over HTTP/1.1.
    Http1,
    /// The body in HTTP/2 DATA frames.
    Http2,
    /// One WebSocket text message per event.
    WebSocket,
}

/// When item evaluations finish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Timing {
    /// At once: every completed item is settled before the next input.
    Settled,
    /// Never on their own: every evaluation is still in flight at the
    /// cancellation.
    InFlight,
}

enum Source {
    Body(ItemAssembler),
    Http2(Http2ResponseSource),
}

/// The proxy's response loop over one cancellable response: frames are
/// admitted in order, completed items are evaluated with the response's
/// signal (each evaluation a future polled by the host), failed items are
/// released unmodified (the pass-through policy), and settled items are
/// released as they settle.
struct Host {
    name: String,
    source: Source,
    rewriter: ResponseRewriter,
    signal: CancelSignal,
    pipeline: Arc<DecisionPipeline>,
    pending: Vec<Pin<Box<dyn Future<Output = PipelineOutcome> + Send>>>,
    frames: Vec<FrameRecord>,
    released: Vec<ReleasedFrame>,
    decisions: Vec<ItemDecision>,
    failed: Vec<(ItemRef, ItemFailureKind)>,
    sink: Http2ResponseSink,
    sent: Vec<Http2Frame>,
}

impl Host {
    fn new(body: &Body, carrier: Carrier, pipeline: Arc<DecisionPipeline>) -> Self {
        let transport = match carrier {
            Carrier::WebSocket => Transport::WebSocket,
            _ => body.transport,
        };
        let assembler = ItemAssembler::new(
            body.format,
            transport,
            AssemblyLimits::default(),
            ItemSelection::ALL,
        );
        Self {
            name: format!("{} over {carrier:?}", body.name),
            source: match carrier {
                Carrier::Http2 => Source::Http2(Http2ResponseSource::new(assembler)),
                _ => Source::Body(assembler),
            },
            rewriter: ResponseRewriter::new(),
            signal: CancelSignal::new(),
            pipeline,
            pending: Vec::new(),
            frames: Vec::new(),
            released: Vec::new(),
            decisions: Vec::new(),
            failed: Vec::new(),
            sink: Http2ResponseSink::new(Http2ResponseSink::DEFAULT_MAX_FRAME_SIZE),
            sent: Vec::new(),
        }
    }

    fn release(&mut self, frames: Vec<ReleasedFrame>) {
        self.sent.extend(self.sink.send(frames.clone()));
        self.released.extend(frames);
    }

    fn handle(&mut self, events: Vec<AssemblyEvent>) {
        for event in events {
            match event {
                AssemblyEvent::Frame(frame) => {
                    self.frames.push(frame.clone());
                    let out = self.rewriter.admit(frame);
                    self.release(out);
                }
                AssemblyEvent::ItemCompleted(item) => {
                    let pipeline = self.pipeline.clone();
                    let signal = self.signal.clone();
                    self.pending.push(Box::pin(async move {
                        pipeline.evaluate_cancellable(item, &signal).await
                    }));
                }
                AssemblyEvent::ItemFailed(failure) => {
                    self.failed.push((failure.item, failure.kind));
                    let out = self.rewriter.release_unmodified(failure.item);
                    self.release(out);
                }
                AssemblyEvent::RepresentationConflict { item, .. } => {
                    self.rewriter.note_conflict(item);
                }
                _ => {}
            }
        }
        self.pump();
    }

    /// Poll every in-flight evaluation once; settle the finished ones.
    fn pump(&mut self) {
        let waker = Waker::from(Arc::new(CountingWaker(AtomicUsize::new(0))));
        let mut cx = Context::from_waker(&waker);
        let mut still = Vec::new();
        for mut evaluation in std::mem::take(&mut self.pending) {
            match evaluation.as_mut().poll(&mut cx) {
                Poll::Ready(outcome) => {
                    let (decision, out) = self.rewriter.settle(outcome);
                    self.decisions.push(decision);
                    self.release(out);
                }
                Poll::Pending => still.push(evaluation),
            }
        }
        self.pending = still;
    }

    fn input(&mut self, chunk: &[u8]) {
        let now = Instant::now();
        let events = match &mut self.source {
            Source::Body(assembler) if assembler.transport() == Transport::WebSocket => {
                assembler.push_message(MessageKind::Text, chunk, now)
            }
            Source::Body(assembler) => assembler.push(chunk, now),
            Source::Http2(source) => source.data(chunk, false, now).expect("open stream"),
        };
        self.handle(events);
    }

    /// The upstream failed: a reset (HTTP/2) or a connection error.
    fn upstream_abort(&mut self) {
        self.signal.cancel(AbortCause::UpstreamCancelled);
        let events = match &mut self.source {
            Source::Body(assembler) => assembler.abort(AbortCause::UpstreamCancelled),
            Source::Http2(source) => source.reset(8).expect("reset of an open stream"),
        };
        self.handle(events);
    }

    /// The agent connection closed.
    fn downstream_disconnect(&mut self) {
        self.rewriter.disconnect();
        self.signal.cancel(AbortCause::DownstreamDisconnect);
        let events = match &mut self.source {
            Source::Body(assembler) => assembler.abort(AbortCause::DownstreamDisconnect),
            Source::Http2(source) => source.abort(AbortCause::DownstreamDisconnect),
        };
        self.handle(events);
    }

    /// The HTTP/2 stream end the sink emits now, if any.
    fn finish_http2(&mut self) -> Option<Vec<Http2Frame>> {
        let Source::Http2(source) = &self.source else {
            return None;
        };
        let end = source.end().cloned().unwrap_or(Http2End::EndStream);
        self.sink.finish(&end, &self.rewriter)
    }
}

/// The inputs of `body` over `carrier` (byte chunks, or one payload per
/// message) and the input index after which each frame boundary lies.
fn inputs(body: &Body, carrier: Carrier) -> Vec<Vec<u8>> {
    match carrier {
        Carrier::WebSocket => sse_payloads(&body.input),
        // Split the body into its frames plus a split inside each frame,
        // so aborts land between and inside events.
        _ => {
            let (frames, _) = assemble(body);
            let mut chunks = Vec::new();
            for frame in frames {
                let middle = frame.raw.len() / 2;
                chunks.push(frame.raw[..middle].to_vec());
                chunks.push(frame.raw[middle..].to_vec());
            }
            chunks.retain(|chunk| !chunk.is_empty());
            chunks
        }
    }
}

fn carriers(body: &Body) -> Vec<Carrier> {
    let mut carriers = vec![Carrier::Http1, Carrier::Http2];
    if body.format == WireFormat::OpenAiResponses && body.transport == Transport::Sse {
        carriers.push(Carrier::WebSocket);
    }
    carriers
}

/// A correcting pipeline whose evaluations finish at once or never.
fn response_pipeline(
    timing: Timing,
    probe: &Arc<Probe>,
) -> (Arc<DecisionPipeline>, Vec<Arc<Staged>>) {
    let pace = match timing {
        Timing::Settled => Pace::After(0),
        Timing::InFlight => Pace::Never,
    };
    let stages = vec![
        Staged::new("zqa", Pace::After(0), probe),
        Staged::new("zqb", pace, probe),
    ];
    let pipeline = Arc::new(pipeline(
        PipelineMode::Correct,
        FallbackPolicy::Passthrough,
        &stages,
    ));
    (pipeline, stages)
}

/// Corrected frames of the uncancelled run over `carrier`, by frame id.
fn corrected_over(body: &Body, carrier: Carrier) -> HashMap<FrameId, Arc<[u8]>> {
    let probe = Arc::new(Probe::default());
    let (pipeline, _) = response_pipeline(Timing::Settled, &probe);
    let mut host = Host::new(body, carrier, pipeline);
    for chunk in inputs(body, carrier) {
        host.input(&chunk);
    }
    let now = Instant::now();
    let events = match &mut host.source {
        Source::Body(assembler) => assembler.finish(now),
        Source::Http2(source) => source.data(&[], true, now).expect("END_STREAM"),
    };
    host.handle(events);
    assert!(host.pending.is_empty() && host.rewriter.held_frames() == 0);
    host.released.into_iter().map(|f| (f.id, f.bytes)).collect()
}

/// Leak and notice checks common to both cancellations.
fn assert_no_leak(
    host: &Host,
    probe: &Probe,
    stages: &[Arc<Staged>],
    cause: AbortCause,
) -> TestResult {
    let name = &host.name;
    if !host.pending.is_empty()
        || probe.live.load(Ordering::SeqCst) != 0
        || host.signal.watchers() != 0
    {
        return Err(format!(
            "{name}: {} evaluations, {} plugin futures, {} registrations left",
            host.pending.len(),
            probe.live.load(Ordering::SeqCst),
            host.signal.watchers()
        )
        .into());
    }
    let in_flight = host
        .decisions
        .iter()
        .filter(|d| d.host_failure == Some(HostFailure::Cancelled(cause)))
        .filter(|d| d.stages.iter().any(|s| matches!(s.result, StageResult::Cancelled { .. })))
        .count();
    let notices: Vec<CancelNotice> = stages.iter().flat_map(|s| s.notices()).collect();
    if notices.len() != in_flight || notices.iter().any(|n| n.cause != Some(cause)) {
        return Err(format!(
            "{name}: {} notices for {in_flight} interrupted evaluations",
            notices.len()
        )
        .into());
    }
    Ok(())
}

/// The provider aborts in the middle of an item — after every input chunk
/// of every streamed fixture, over HTTP/1.1, HTTP/2 and WebSocket, with
/// item evaluations already settled or still in flight. The agent receives
/// exactly the provider bytes it received (released unmodified under the
/// pass-through policy) plus complete corrections of items that committed
/// before the abort, never a partially transformed item; HTTP/2 ends with
/// the upstream's `RST_STREAM`; and nothing leaks.
#[test]
fn test_upstream_abort_mid_item_releases_no_partial_transformed_output() {
    run_logged(
        "test_upstream_abort_mid_item_releases_no_partial_transformed_output",
        |log| {
            let mut runs = 0;
            for body in corpus() {
                for carrier in carriers(&body) {
                    let corrected = corrected_over(&body, carrier);
                    let chunks = inputs(&body, carrier);
                    for cut in 0..=chunks.len() {
                        for timing in [Timing::Settled, Timing::InFlight] {
                            upstream_abort_once(&body, carrier, &chunks, cut, timing, &corrected)?;
                            runs += 1;
                        }
                    }
                    writeln!(
                        log,
                        "{} over {carrier:?}: {} abort points",
                        body.name,
                        chunks.len() + 1
                    )?;
                }
            }
            writeln!(log, "{runs} upstream aborts")?;
            Ok(())
        },
    );
}

fn upstream_abort_once(
    body: &Body,
    carrier: Carrier,
    chunks: &[Vec<u8>],
    cut: usize,
    timing: Timing,
    corrected: &HashMap<FrameId, Arc<[u8]>>,
) -> TestResult {
    let probe = Arc::new(Probe::default());
    let (pipeline, stages) = response_pipeline(timing, &probe);
    let mut host = Host::new(body, carrier, pipeline);
    host.name = format!(
        "{} upstream abort after {cut} inputs, {timing:?}",
        host.name
    );
    for chunk in &chunks[..cut] {
        host.input(chunk);
    }
    let settled_before: Vec<ItemRef> = host.decisions.iter().map(|d| d.item).collect();
    host.upstream_abort();
    let name = host.name.clone();
    // The cancellation reached every in-flight evaluation within one poll.
    assert_no_leak(&host, &probe, &stages, AbortCause::UpstreamCancelled)?;
    let committed: Vec<ItemRef> = host
        .decisions
        .iter()
        .filter(|d| d.correction.is_some())
        .map(|d| d.item)
        .collect();
    if committed.iter().any(|item| !settled_before.contains(item)) {
        return Err(format!("{name}: an item committed after the abort").into());
    }
    if timing == Timing::InFlight && !committed.is_empty() {
        return Err(format!("{name}: an in-flight item committed").into());
    }
    assert_no_partial_transform(&name, &host.frames, &host.released, &committed, corrected)?;
    // Pass-through: every frame was released, so the agent received
    // exactly the provider bytes up to the abort except complete
    // corrections.
    if host.rewriter.held_frames() != 0 || host.released.len() != host.frames.len() {
        return Err(format!("{name}: frames still withheld after the abort").into());
    }
    if committed.is_empty() {
        let output: Vec<u8> = host.released.iter().flat_map(|f| f.bytes.iter().copied()).collect();
        let received: Vec<u8> = chunks[..cut].concat();
        if output != received {
            return Err(format!("{name}: the agent did not receive the provider bytes").into());
        }
    }
    for decision in &host.decisions {
        let cancelled =
            decision.host_failure == Some(HostFailure::Cancelled(AbortCause::UpstreamCancelled));
        if !settled_before.contains(&decision.item)
            && (!cancelled || decision.disposition != Disposition::Original)
        {
            return Err(format!("{name}: in-flight item settled as {decision:?}").into());
        }
    }
    // Items open at the abort failed as cancelled.
    if host.failed.iter().any(|(_, kind)| {
        !matches!(
            kind,
            ItemFailureKind::Cancelled {
                cause: AbortCause::UpstreamCancelled
            }
        )
    }) {
        return Err(format!("{name}: failures {:?}", host.failed).into());
    }
    if carrier == Carrier::Http2 {
        let end = host.finish_http2().ok_or("the sink cannot end the stream")?;
        if end != vec![Http2Frame::Reset(8)] || !host.sink.is_ended() {
            return Err(format!("{name}: HTTP/2 end {end:?}").into());
        }
        let data: Vec<u8> = host
            .sent
            .iter()
            .flat_map(|frame| match frame {
                Http2Frame::Data { payload, .. } => payload.to_vec(),
                _ => Vec::new(),
            })
            .collect();
        let released: Vec<u8> =
            host.released.iter().flat_map(|f| f.bytes.iter().copied()).collect();
        if data != released {
            return Err(format!("{name}: HTTP/2 DATA differs from the released frames").into());
        }
    }
    Ok(())
}

/// The agent disconnects in the middle of an item — after every input
/// chunk, over every carrier, with evaluations settled or in flight. Before
/// the disconnect the agent received only provider bytes and complete
/// corrections; after it nothing at all is released — not the rest of the
/// response, not an item settled afterwards, not a failed item — every
/// in-flight evaluation is cancelled and recorded as discarded, and nothing
/// leaks.
#[test]
fn test_downstream_disconnect_mid_item_releases_nothing_more() {
    run_logged(
        "test_downstream_disconnect_mid_item_releases_nothing_more",
        |log| {
            let mut runs = 0;
            for body in corpus() {
                for carrier in carriers(&body) {
                    let corrected = corrected_over(&body, carrier);
                    let chunks = inputs(&body, carrier);
                    for cut in 0..=chunks.len() {
                        for timing in [Timing::Settled, Timing::InFlight] {
                            disconnect_once(&body, carrier, &chunks, cut, timing, &corrected)?;
                            runs += 1;
                        }
                    }
                    writeln!(
                        log,
                        "{} over {carrier:?}: {} disconnect points",
                        body.name,
                        chunks.len() + 1
                    )?;
                }
            }
            writeln!(log, "{runs} downstream disconnects")?;
            Ok(())
        },
    );
}

fn disconnect_once(
    body: &Body,
    carrier: Carrier,
    chunks: &[Vec<u8>],
    cut: usize,
    timing: Timing,
    corrected: &HashMap<FrameId, Arc<[u8]>>,
) -> TestResult {
    let probe = Arc::new(Probe::default());
    let (pipeline, stages) = response_pipeline(timing, &probe);
    let mut host = Host::new(body, carrier, pipeline);
    host.name = format!("{} disconnect after {cut} inputs, {timing:?}", host.name);
    for chunk in &chunks[..cut] {
        host.input(chunk);
    }
    let released_before = host.released.len();
    let sent_before = host.sent.len();
    let settled_before: Vec<ItemRef> = host.decisions.iter().map(|d| d.item).collect();
    let held = host.rewriter.held_frames();
    let admitted_before = host.frames.len();
    host.downstream_disconnect();
    let name = host.name.clone();
    assert_no_leak(&host, &probe, &stages, AbortCause::DownstreamDisconnect)?;
    // The rest of the response still arrives from upstream (a proxy may not
    // have stopped reading yet): all of it is discarded.
    for chunk in &chunks[cut..] {
        host.input(chunk);
    }
    if host.released.len() != released_before || host.sent.len() != sent_before {
        return Err(format!("{name}: frames released after the disconnect").into());
    }
    let committed: Vec<ItemRef> = host
        .decisions
        .iter()
        .filter(|d| d.correction.is_some())
        .map(|d| d.item)
        .collect();
    if committed.iter().any(|item| !settled_before.contains(item)) {
        return Err(format!("{name}: an item committed after the disconnect").into());
    }
    assert_no_partial_transform(&name, &host.frames, &host.released, &committed, corrected)?;
    for decision in &host.decisions {
        if !settled_before.contains(&decision.item)
            && (decision.disposition != Disposition::Discarded
                || decision.delivered_digest.is_some()
                || decision.host_failure
                    != Some(HostFailure::Cancelled(AbortCause::DownstreamDisconnect)))
        {
            return Err(format!("{name}: {decision:?}").into());
        }
    }
    if timing == Timing::InFlight && !committed.is_empty() {
        return Err(format!("{name}: an in-flight item committed").into());
    }
    if !host.rewriter.is_disconnected()
        || host.rewriter.held_frames() != 0
        // Every withheld frame plus every frame admitted afterwards.
        || host.rewriter.discarded_frames() != held + host.frames.len() - admitted_before
    {
        return Err(format!("{name}: rewriter state after the disconnect").into());
    }
    if carrier == Carrier::Http2 {
        let end = host.finish_http2().ok_or("the sink cannot end the stream")?;
        if !end.is_empty() || !host.sink.is_ended() || host.sink.send(Vec::new()) != Vec::new() {
            return Err(format!("{name}: frames for a disconnected stream: {end:?}").into());
        }
    }
    Ok(())
}
