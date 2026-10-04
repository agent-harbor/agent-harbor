// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Active Proxy M2b verification: the `CorrectionPlugin` decision pipeline,
//! atomic item transactions with precondition digests, the lossless
//! unchanged-item fast path, and provider-shaped re-encoding of committed
//! corrections.
//!
//! Every test drives the real M2a [`ItemAssembler`] over the M2a wire
//! fixtures (`tests/fixtures/`, the same documented OpenAI Chat, OpenAI
//! Responses, Anthropic Messages, and Gemini shapes in JSON and SSE form)
//! into a [`ResponseRewriter`], exactly as the proxy will: frames are
//! admitted in order, each completed item is evaluated by a
//! [`DecisionPipeline`] and settled, failed items are released unmodified,
//! and representation conflicts are reported. Re-encoded output is parsed
//! again by a fresh assembler, which cross-checks every repeated
//! representation, so an inconsistent rewrite fails the test.
//!
//! Transports: JSON bodies and SSE; since M2c also the same bodies in
//! HTTP/2 DATA frames through the real `h2` 0.4 stack on both sides of the
//! proxy (`tests/support/h2_wire.rs`), and OpenAI Responses over WebSocket,
//! one event per message, through tungstenite 0.24 on both sides
//! (`tests/support/ws_wire.rs`). Cancellation is `tests/item_cancellation.rs`.

use std::collections::{BTreeSet, HashMap};
use std::error::Error;
use std::fs::File;
use std::future::Future;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_active_proxy::{
    ArgumentCarrier, AssemblyEvent, AssemblyLimits, CandidateRevision, CorrectionPlugin,
    DecisionKind, DecisionPipeline, DigestKey, Disposition, EncodeError, EvaluationRequest,
    FrameCarrier, FrameId, FrameKind, FrameRecord, HostFailure, Http2Frame, Http2ResponseSink,
    Http2ResponseSource, ItemAssembler, ItemBody, ItemDecision, ItemDigest, ItemRef, ItemSelection,
    ItemTransaction, LimitKind, LogicalItem, PipelineMode, PipelineStage, PluginFuture, Proposal,
    ProposalRejection, ReleasedFrame, Replacement, RepresentationRole, ResponseRewriter,
    RuleRevision, StageDecision, StageOrdinal, StageResult, ToolInput, Transport, WireFormat,
};
use ah_domain_types::active_proxy::FallbackPolicy;
use tungstenite::Message;

#[path = "support/h2_wire.rs"]
mod h2_wire;
#[path = "support/ws_wire.rs"]
mod ws_wire;

use h2_wire::Wire;

type TestResult = Result<(), Box<dyn Error>>;

// ----------------------------------------------------------------- fixtures

struct Fixture {
    name: &'static str,
    format: WireFormat,
    transport: Transport,
    raw: &'static [u8],
    crlf: bool,
}

macro_rules! fixture {
    ($name:literal, $format:ident, $transport:ident, $crlf:literal) => {
        Fixture {
            name: $name,
            format: WireFormat::$format,
            transport: Transport::$transport,
            raw: include_bytes!(concat!("fixtures/", $name)),
            crlf: $crlf,
        }
    };
}

const FIXTURES: &[Fixture] = &[
    fixture!("openai_chat_tools.sse", OpenAiChatCompletions, Sse, false),
    fixture!("openai_chat_tools.json", OpenAiChatCompletions, Json, false),
    fixture!(
        "openai_chat_interleaved.sse",
        OpenAiChatCompletions,
        Sse,
        false
    ),
    fixture!("openai_responses_tools.sse", OpenAiResponses, Sse, false),
    fixture!("openai_responses_tools.json", OpenAiResponses, Json, false),
    fixture!(
        "openai_responses_interleaved.sse",
        OpenAiResponses,
        Sse,
        false
    ),
    fixture!(
        "anthropic_messages_tools.sse",
        AnthropicMessages,
        Sse,
        false
    ),
    fixture!(
        "anthropic_messages_tools.json",
        AnthropicMessages,
        Json,
        false
    ),
    fixture!(
        "gemini_generate_content_tools.sse",
        GeminiGenerateContent,
        Sse,
        true
    ),
    fixture!(
        "gemini_generate_content_tools.json",
        GeminiGenerateContent,
        Json,
        false
    ),
];

/// One response body.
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

fn fixture_body(fixture: &Fixture) -> Body {
    Body {
        name: fixture.name.to_owned(),
        format: fixture.format,
        transport: fixture.transport,
        input: if fixture.crlf {
            crlf(fixture.raw)
        } else {
            fixture.raw.to_vec()
        },
    }
}

fn body_named(name: &str) -> Body {
    let fixture = FIXTURES
        .iter()
        .find(|fixture| fixture.name == name)
        .unwrap_or_else(|| panic!("unknown fixture {name}"));
    fixture_body(fixture)
}

/// Every fixture plus the Gemini JSON-array and Code Assist forms.
fn corpus() -> Vec<Body> {
    let mut bodies: Vec<Body> = FIXTURES.iter().map(fixture_body).collect();
    let gemini = body_named("gemini_generate_content_tools.sse");
    let text = String::from_utf8(gemini.input.clone()).expect("UTF-8 fixture");
    let blocks: Vec<&str> = text
        .split("\r\n\r\n")
        .filter_map(|block| block.strip_prefix("data: "))
        .collect();
    bodies.push(Body {
        name: "gemini_stream_array.json".to_owned(),
        format: WireFormat::GeminiGenerateContent,
        transport: Transport::Json,
        input: format!("[{}]", blocks.join(",\r\n")).into_bytes(),
    });
    let mut envelope = String::new();
    for data in &blocks {
        envelope.push_str("data: {\"response\": ");
        envelope.push_str(data);
        envelope.push_str(",\"traceId\": \"4f1c0a9be2d37a58\",\"metadata\": {}}\r\n\r\n");
    }
    bodies.push(Body {
        name: "gemini_code_assist_envelope.sse".to_owned(),
        format: WireFormat::GeminiGenerateContent,
        transport: Transport::Sse,
        input: envelope.into_bytes(),
    });
    bodies
}

fn custom_body(name: &str, format: WireFormat, transport: Transport, input: &str) -> Body {
    Body {
        name: name.to_owned(),
        format,
        transport,
        input: input.as_bytes().to_vec(),
    }
}

// ----------------------------------------------------------------- plugins

const NOTE: &str = "direnv exec \"/workspace/app\" ✓\n\\tab\t</x> Héllo";
const KEY: [u8; 32] = [0x5a; 32];

fn digest_key() -> DigestKey {
    DigestKey::new(KEY)
}

fn rule(id: &str) -> RuleRevision {
    RuleRevision::new(id, "rev-1")
}

/// The replacement a tagged corrector proposes for `body`: JSON arguments
/// gain a leading `ah_<tag>` member, free-form input and text gain a
/// trailing tagged line. Every replacement carries quotes, a backslash, a
/// newline, a tab, and non-ASCII text so every escaping path is exercised.
fn replacement_for(body: &ItemBody, tag: &str) -> Option<Replacement> {
    match body {
        ItemBody::ToolCall(call) => match &call.input {
            ToolInput::Json(arguments) => {
                let object = arguments.value()?.as_object()?;
                let note = serde_json::to_string(&format!("{tag}: {NOTE}")).ok()?;
                let member = format!("\"ah_{tag}\":{note}");
                let inner = arguments.text().trim().strip_prefix('{')?;
                let text = if object.is_empty() {
                    format!("{{{member}}}")
                } else {
                    format!("{{{member},{inner}")
                };
                Some(Replacement::ToolArguments { text })
            }
            ToolInput::Freeform { text } => Some(Replacement::ToolFreeform {
                text: format!("{text}*** {tag}: {NOTE}\n"),
            }),
        },
        ItemBody::Text(item) => Some(Replacement::Text {
            text: format!("{} [{tag}: {NOTE}]", item.text),
        }),
    }
}

type Filter = Arc<dyn Fn(&LogicalItem) -> bool + Send + Sync>;

fn all_items() -> Filter {
    Arc::new(|_| true)
}

fn tools_only() -> Filter {
    Arc::new(|item| item.tool_call().is_some())
}

/// A deterministic correcting stage.
struct Corrector {
    rule: RuleRevision,
    tag: &'static str,
    filter: Filter,
    seen: Mutex<Vec<EvaluationRequest>>,
}

impl Corrector {
    fn new(tag: &'static str, filter: Filter) -> Arc<Self> {
        Arc::new(Self {
            rule: rule(tag),
            tag,
            filter,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn decide(&self, request: &EvaluationRequest) -> StageDecision {
        if !(self.filter)(&request.original) {
            return StageDecision::Unchanged;
        }
        match replacement_for(&request.candidate.body, self.tag) {
            Some(replacement) => StageDecision::Proposal(Proposal {
                rule: self.rule.clone(),
                input_revision: request.candidate.revision,
                precondition_digest: request.candidate.digest,
                replacement,
            }),
            None => StageDecision::Unchanged,
        }
    }
}

impl CorrectionPlugin for Corrector {
    fn evaluate(&self, request: EvaluationRequest) -> PluginFuture<'_> {
        let decision = self.decide(&request);
        self.seen.lock().expect("request log").push(request);
        Box::pin(async move { decision })
    }
}

/// Always `unchanged`.
struct Noop;

impl CorrectionPlugin for Noop {
    fn evaluate(&self, _request: EvaluationRequest) -> PluginFuture<'_> {
        Box::pin(async { StageDecision::Unchanged })
    }
}

/// Proposes exactly the current candidate content: a valid, idempotent
/// proposal that must not create a revision.
struct Idempotent;

impl CorrectionPlugin for Idempotent {
    fn evaluate(&self, request: EvaluationRequest) -> PluginFuture<'_> {
        let replacement = match &*request.candidate.body {
            ItemBody::ToolCall(call) => match &call.input {
                ToolInput::Json(arguments) => Replacement::ToolArguments {
                    text: arguments.text().to_owned(),
                },
                ToolInput::Freeform { text } => Replacement::ToolFreeform { text: text.clone() },
            },
            ItemBody::Text(item) => Replacement::Text {
                text: item.text.clone(),
            },
        };
        let decision = StageDecision::Proposal(Proposal {
            rule: rule("idempotent"),
            input_revision: request.candidate.revision,
            precondition_digest: request.candidate.digest,
            replacement,
        });
        Box::pin(async move { decision })
    }
}

/// How a failing stage fails, for items its filter selects.
#[derive(Clone, Copy, Debug)]
enum Failure {
    PluginError,
    Stale,
    WrongDigest,
    UndeclaredRule,
    Ambiguous,
    InvalidUnrepairable,
    Block,
}

const FAILURES: [Failure; 7] = [
    Failure::PluginError,
    Failure::Stale,
    Failure::WrongDigest,
    Failure::UndeclaredRule,
    Failure::Ambiguous,
    Failure::InvalidUnrepairable,
    Failure::Block,
];

struct Failing {
    failure: Failure,
    filter: Filter,
}

impl CorrectionPlugin for Failing {
    fn evaluate(&self, request: EvaluationRequest) -> PluginFuture<'_> {
        let decision = if (self.filter)(&request.original) {
            let proposal = |rule_id: &str, revision, digest| {
                StageDecision::Proposal(Proposal {
                    rule: rule(rule_id),
                    input_revision: revision,
                    precondition_digest: digest,
                    replacement: replacement_for(&request.candidate.body, "zqgamma")
                        .expect("fixture items are correctable"),
                })
            };
            match self.failure {
                Failure::PluginError => StageDecision::PluginError {
                    reason: "crashed".to_owned(),
                },
                Failure::Stale => {
                    proposal("zqgamma", CandidateRevision(0), request.original_digest)
                }
                Failure::WrongDigest => proposal(
                    "zqgamma",
                    request.candidate.revision,
                    request.original_digest,
                ),
                Failure::UndeclaredRule => proposal(
                    "undeclared",
                    request.candidate.revision,
                    request.candidate.digest,
                ),
                Failure::Ambiguous => StageDecision::Ambiguous {
                    reason: "two repairs".to_owned(),
                },
                Failure::InvalidUnrepairable => StageDecision::InvalidUnrepairable {
                    reason: "no repair".to_owned(),
                },
                Failure::Block => StageDecision::Block {
                    reason: "forbidden".to_owned(),
                },
            }
        } else {
            StageDecision::Unchanged
        };
        Box::pin(async move { decision })
    }
}

/// A stage whose decision stays pending until `open` is set.
struct Gated {
    inner: Arc<Corrector>,
    open: Arc<AtomicBool>,
    polls: Arc<AtomicUsize>,
}

impl CorrectionPlugin for Gated {
    fn evaluate(&self, request: EvaluationRequest) -> PluginFuture<'_> {
        let decision = self.inner.decide(&request);
        let open = self.open.clone();
        let polls = self.polls.clone();
        Box::pin(std::future::poll_fn(move |_cx| {
            polls.fetch_add(1, Ordering::SeqCst);
            if open.load(Ordering::SeqCst) {
                Poll::Ready(decision.clone())
            } else {
                Poll::Pending
            }
        }))
    }
}

fn stage(
    plugin: Arc<dyn CorrectionPlugin>,
    rule_id: &str,
    policy: FallbackPolicy,
) -> PipelineStage {
    PipelineStage {
        plugin,
        rules: vec![rule(rule_id)],
        failure_policy: policy,
    }
}

fn pipeline(
    mode: PipelineMode,
    policy: FallbackPolicy,
    stages: Vec<PipelineStage>,
) -> DecisionPipeline {
    DecisionPipeline::new(
        "pipeline-test-rev",
        mode,
        policy,
        digest_key(),
        AssemblyLimits::default(),
        stages,
    )
}

fn correcting(filter: Filter) -> DecisionPipeline {
    pipeline(
        PipelineMode::Correct,
        FallbackPolicy::Passthrough,
        vec![stage(
            Corrector::new("zqalpha", filter),
            "zqalpha",
            FallbackPolicy::Passthrough,
        )],
    )
}

// ------------------------------------------------------------------ driving

fn block_on<F: Future>(future: F) -> F::Output {
    struct ThreadWaker(std::thread::Thread);
    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Settle {
    /// Evaluate and settle each item as soon as it completes.
    Immediately,
    /// Evaluate and settle every completed item after the body ended, so
    /// conflicts reported later still reach the pending transaction.
    AtEnd,
}

struct Run {
    frames: Vec<FrameRecord>,
    events: Vec<AssemblyEvent>,
    released: Vec<ReleasedFrame>,
    decisions: Vec<ItemDecision>,
    held: usize,
}

impl Run {
    fn output(&self) -> Vec<u8> {
        self.released.iter().flat_map(|frame| frame.bytes.iter().copied()).collect()
    }

    fn raw(&self, id: FrameId) -> &FrameRecord {
        self.frames
            .iter()
            .find(|frame| frame.id == id)
            .expect("released frame was admitted")
    }

    fn completed(&self) -> Vec<Arc<LogicalItem>> {
        completed(&self.events)
    }

    fn decision(&self, item: ItemRef) -> &ItemDecision {
        self.decisions.iter().find(|d| d.item == item).expect("item was decided")
    }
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

/// The proxy's response loop: frames are admitted in order, completed items
/// are evaluated and settled (at once or after the body), failed items are
/// released unmodified, and conflicts are reported.
struct Driver<'p> {
    pipeline: &'p DecisionPipeline,
    settle: Settle,
    rewriter: ResponseRewriter,
    run: Run,
    pending: Vec<Arc<LogicalItem>>,
}

impl<'p> Driver<'p> {
    fn new(pipeline: &'p DecisionPipeline, settle: Settle) -> Self {
        Self {
            pipeline,
            settle,
            rewriter: ResponseRewriter::new(),
            run: Run {
                frames: Vec::new(),
                events: Vec::new(),
                released: Vec::new(),
                decisions: Vec::new(),
                held: 0,
            },
            pending: Vec::new(),
        }
    }

    /// Handle assembler events; returns the frames released by them.
    fn handle(&mut self, events: Vec<AssemblyEvent>) -> Vec<ReleasedFrame> {
        let mut released = Vec::new();
        for event in events {
            self.run.events.push(event.clone());
            match event {
                AssemblyEvent::Frame(frame) => {
                    self.run.frames.push(frame.clone());
                    released.extend(self.rewriter.admit(frame));
                }
                AssemblyEvent::ItemCompleted(item) if self.settle == Settle::Immediately => {
                    released.extend(self.settle_item(item));
                }
                AssemblyEvent::ItemCompleted(item) => self.pending.push(item),
                AssemblyEvent::ItemFailed(failure) => {
                    released.extend(self.rewriter.release_unmodified(failure.item));
                }
                AssemblyEvent::RepresentationConflict { item, .. } => {
                    self.rewriter.note_conflict(item);
                }
                _ => {}
            }
        }
        self.run.released.extend(released.iter().cloned());
        released
    }

    fn settle_item(&mut self, item: Arc<LogicalItem>) -> Vec<ReleasedFrame> {
        let (decision, released) = self.rewriter.settle(block_on(self.pipeline.evaluate(item)));
        self.run.decisions.push(decision);
        released
    }

    /// Settle every deferred item, then report what stayed withheld.
    fn finish(mut self) -> Run {
        for item in std::mem::take(&mut self.pending) {
            let released = self.settle_item(item);
            self.run.released.extend(released);
        }
        self.run.held = self.rewriter.held_frames();
        self.run
    }
}

fn drive(body: &Body, cuts: &[usize], pipeline: &DecisionPipeline, settle: Settle) -> Run {
    let now = Instant::now();
    let mut assembler = ItemAssembler::new(
        body.format,
        body.transport,
        AssemblyLimits::default(),
        ItemSelection::ALL,
    );
    let mut driver = Driver::new(pipeline, settle);
    let mut last = 0;
    for &cut in cuts.iter().chain(std::iter::once(&body.input.len())) {
        driver.handle(assembler.push(&body.input[last..cut], now));
        last = cut;
    }
    driver.handle(assembler.finish(now));
    driver.finish()
}

/// One response over HTTP/2 on both sides of the proxy.
struct Http2Run {
    run: Run,
    /// What the proxy's sink emitted downstream.
    sent: Vec<Http2Frame>,
    /// What the downstream `h2` client received.
    received: Vec<Wire>,
}

/// The sink's frames as stream events for the downstream `h2` server.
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

fn trailers() -> http::HeaderMap {
    let mut trailers = http::HeaderMap::new();
    trailers.insert(
        "x-upstream-duration-ms",
        http::HeaderValue::from_static("812"),
    );
    trailers
}

/// `body` served by a real upstream `h2` server in DATA frames split at
/// `cuts` (ending with trailers when `with_trailers`), read by the proxy's
/// `h2` client into an [`Http2ResponseSource`], released through the
/// rewriter into an [`Http2ResponseSink`] for a peer with `max_frame_size`,
/// and sent by the proxy's `h2` server to a real downstream client.
fn drive_h2(
    body: &Body,
    cuts: &[usize],
    pipeline: &DecisionPipeline,
    with_trailers: bool,
    max_frame_size: u32,
) -> Http2Run {
    let now = Instant::now();
    let mut upstream: Vec<Wire> = Vec::new();
    let mut last = 0;
    for &cut in cuts.iter().chain(std::iter::once(&body.input.len())) {
        if cut > last {
            upstream.push(Wire::Data(bytes::Bytes::copy_from_slice(
                &body.input[last..cut],
            )));
        }
        last = cut;
    }
    if with_trailers {
        upstream.push(Wire::Trailers(trailers()));
    }
    let arrived = h2_wire::transfer(&upstream);
    let assembler = ItemAssembler::new(
        body.format,
        body.transport,
        AssemblyLimits::default(),
        ItemSelection::ALL,
    );
    let mut source = Http2ResponseSource::new(assembler);
    let mut driver = Driver::new(pipeline, Settle::Immediately);
    let mut sink = Http2ResponseSink::new(max_frame_size);
    let released = driver.handle(h2_wire::feed(&mut source, &arrived, now));
    let mut sent = sink.send(released);
    let end = source.end().cloned().expect("the upstream stream ended");
    sent.extend(sink.finish(&end, &driver.rewriter).expect("nothing withheld"));
    let received = h2_wire::transfer(&wire_of(&sent));
    Http2Run {
        run: driver.finish(),
        sent,
        received,
    }
}

/// The HTTP/2 fast path: the downstream client received exactly the
/// provider body and stream end; every DATA payload the sink emitted is a
/// zero-copy slice of the assembler's own frame allocation, in order,
/// none longer than the peer's maximum frame size; and the stream ended
/// only after every frame.
fn assert_http2_fast_path(
    name: &str,
    body: &Body,
    h2: &Http2Run,
    with_trailers: bool,
) -> TestResult {
    assert_lossless_fast_path(name, &h2.run, &body.input)?;
    let mut slices = h2.sent.iter();
    for released in &h2.run.released {
        let raw = &h2.run.raw(released.id).raw;
        let mut offset = 0;
        while offset < raw.len() {
            let Some(Http2Frame::Data {
                payload,
                end_stream: false,
            }) = slices.next()
            else {
                return Err(format!("{name}: {} has no DATA frame", released.id).into());
            };
            if payload.as_ptr() != raw[offset..].as_ptr()
                || payload.len() > Http2ResponseSink::DEFAULT_MAX_FRAME_SIZE as usize
            {
                return Err(
                    format!("{name}: {} DATA is not a zero-copy slice", released.id).into(),
                );
            }
            offset += payload.len();
        }
    }
    let end: Vec<&Http2Frame> = slices.collect();
    let expected_end = if with_trailers {
        Http2Frame::Trailers(trailers())
    } else {
        Http2Frame::Data {
            payload: bytes::Bytes::new(),
            end_stream: true,
        }
    };
    if end != [&expected_end] {
        return Err(format!("{name}: stream end {end:?}").into());
    }
    let data: Vec<u8> = h2
        .received
        .iter()
        .flat_map(|wire| match wire {
            Wire::Data(data) => data.to_vec(),
            _ => Vec::new(),
        })
        .collect();
    let downstream_trailers: Vec<&Wire> =
        h2.received.iter().filter(|w| !matches!(w, Wire::Data(_))).collect();
    let expected_trailers = if with_trailers {
        vec![Wire::Trailers(trailers())]
    } else {
        Vec::new()
    };
    if data != body.input || downstream_trailers != expected_trailers.iter().collect::<Vec<_>>() {
        return Err(format!(
            "{name}: the downstream HTTP/2 client did not receive the provider response"
        )
        .into());
    }
    Ok(())
}

/// The Responses events of an SSE body as WebSocket text messages.
fn websocket_messages(body: &Body) -> Vec<Message> {
    let text = String::from_utf8(body.input.clone()).expect("UTF-8 body");
    text.replace("\r\n", "\n")
        .split("\n\n")
        .filter(|block| !block.is_empty())
        .filter_map(|block| block.lines().find_map(|line| line.strip_prefix("data: ")))
        .map(|data| Message::text(data.to_owned()))
        .collect()
}

/// One WebSocket response through the proxy: the provider's messages are
/// framed by tungstenite into fragmented frames and read back by the
/// proxy's tungstenite reader, assembled, released, and sent as messages,
/// which a downstream tungstenite reader receives.
struct WebSocketRun {
    run: Run,
    /// Messages the proxy received from upstream.
    upstream: Vec<Message>,
    /// Messages the proxy sent downstream.
    sent: Vec<Message>,
    /// Messages the downstream client read.
    received: Vec<Message>,
}

fn drive_ws(
    format: WireFormat,
    messages: &[Message],
    pipeline: &DecisionPipeline,
    rng: &mut SplitMix,
) -> WebSocketRun {
    let now = Instant::now();
    let wire = ws_wire::encode(messages, &mut |_, length| random_cuts(rng, length), true);
    let upstream = ws_wire::decode(&wire, &random_cuts(rng, wire.len()));
    let mut assembler = ItemAssembler::new(
        format,
        Transport::WebSocket,
        AssemblyLimits::default(),
        ItemSelection::ALL,
    );
    let mut driver = Driver::new(pipeline, Settle::Immediately);
    let mut sent = Vec::new();
    for message in &upstream {
        let events = assembler.push_websocket(message, now).expect("a message");
        sent.extend(driver.handle(events).iter().filter_map(ReleasedFrame::to_message));
    }
    sent.extend(
        driver
            .handle(assembler.finish(now))
            .iter()
            .filter_map(ReleasedFrame::to_message),
    );
    let run = driver.finish();
    let downstream = ws_wire::encode(&sent, &mut |_, _| Vec::new(), false);
    let received = ws_wire::decode(&downstream, &[]);
    WebSocketRun {
        run,
        upstream,
        sent,
        received,
    }
}

/// The WebSocket fast path: every message (data and control) is released
/// as the identical payload allocation the assembler produced and sent as
/// the same message, so the downstream client reads exactly the provider's
/// messages.
fn assert_websocket_fast_path(name: &str, ws: &WebSocketRun) -> TestResult {
    let payloads: Vec<u8> =
        ws.upstream.iter().flat_map(|message| message.clone().into_data()).collect();
    assert_lossless_fast_path(name, &ws.run, &payloads)?;
    for released in &ws.run.released {
        if !matches!(released.carrier, FrameCarrier::Message(_)) {
            return Err(format!("{name}: {} is not a message", released.id).into());
        }
    }
    if ws.sent != ws.upstream || ws.received != ws.upstream {
        return Err(format!("{name}: the downstream messages differ from the provider's").into());
    }
    Ok(())
}

fn reparse(body: &Body, output: &[u8]) -> Vec<AssemblyEvent> {
    let now = Instant::now();
    let mut assembler = ItemAssembler::new(
        body.format,
        body.transport,
        AssemblyLimits::default(),
        ItemSelection::ALL,
    );
    let mut events = assembler.push(output, now);
    events.extend(assembler.finish(now));
    events
}

// ------------------------------------------------------------- partitions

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

/// Every single split for small bodies, otherwise every split within
/// `radius` bytes of a frame boundary; byte-at-a-time; and `random` seeded
/// partitions.
fn partitions(
    input: &[u8],
    frames: &[FrameRecord],
    radius: usize,
    random: usize,
    rng: &mut SplitMix,
) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    if input.len() <= 2048 {
        out.extend((0..=input.len()).map(|cut| vec![cut]));
    } else {
        let mut cuts = BTreeSet::new();
        for frame in frames {
            let boundary = frame.span.end as usize;
            for cut in boundary.saturating_sub(radius)..=(boundary + radius).min(input.len()) {
                cuts.insert(cut);
            }
        }
        out.extend(cuts.into_iter().map(|cut| vec![cut]));
    }
    out.push((1..input.len()).collect());
    out.extend((0..random).map(|_| random_cuts(rng, input.len())));
    out
}

// ------------------------------------------------------------------ oracles

/// Output equals input and every frame is released, in order, as the very
/// allocation the assembler produced.
fn assert_lossless_fast_path(name: &str, run: &Run, input: &[u8]) -> TestResult {
    if run.output() != input {
        return Err(format!("{name}: output differs from the provider bytes").into());
    }
    if run.held != 0 || run.released.len() != run.frames.len() {
        return Err(format!(
            "{name}: {} of {} frames released, {} held",
            run.released.len(),
            run.frames.len(),
            run.held
        )
        .into());
    }
    for (released, frame) in run.released.iter().zip(&run.frames) {
        if released.id != frame.id
            || released.rewritten
            || !Arc::ptr_eq(&released.bytes, &frame.raw)
        {
            return Err(format!("{name}: {} left the raw fast path", frame.id).into());
        }
    }
    Ok(())
}

/// Frames are released in stream order and none twice.
fn assert_in_order(name: &str, run: &Run) -> TestResult {
    let ids: Vec<u64> = run.released.iter().map(|frame| frame.id.0).collect();
    if ids.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(format!("{name}: frames released out of order: {ids:?}").into());
    }
    Ok(())
}

const CONTENT_FIELDS: [&str; 6] = ["arguments", "input", "args", "text", "refusal", "content"];

/// The data payload of one SSE block (WHATWG field parsing, BOM tolerated).
fn sse_payload(raw: &[u8]) -> Option<serde_json::Value> {
    let text = std::str::from_utf8(raw).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut data: Option<String> = None;
    for line in normalized.split('\n') {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (name, value) = match line.split_once(':') {
            Some((name, value)) => (name, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        if name == "data" {
            match data.as_mut() {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => data = Some(value.to_owned()),
            }
        }
    }
    serde_json::from_str(&data?).ok()
}

fn frame_payload(frame: &FrameRecord, bytes: &[u8]) -> Option<serde_json::Value> {
    match frame.kind {
        FrameKind::JsonBody => serde_json::from_slice(bytes).ok(),
        _ => sse_payload(bytes),
    }
}

/// The complete content of a corrected item: the argument document, the
/// free-form input, or the text.
fn content_of(item: &LogicalItem) -> (String, bool) {
    match &item.body {
        ItemBody::ToolCall(call) => match &call.input {
            ToolInput::Json(arguments) => (
                arguments.text().to_owned(),
                arguments.carrier() == ArgumentCarrier::JsonValue,
            ),
            ToolInput::Freeform { text } => (text.clone(), false),
        },
        ItemBody::Text(text) => (text.text.clone(), false),
    }
}

/// Independent oracle over the released bytes: every streamed fragment of a
/// corrected item concatenates to the corrected content, every complete copy
/// and every echo equals it, and every frame that carries no corrected item
/// is the identical raw allocation.
fn assert_every_representation_rewritten(name: &str, run: &Run) -> TestResult {
    let corrected: HashMap<ItemRef, Arc<LogicalItem>> = run
        .decisions
        .iter()
        .filter_map(|d| d.correction.as_ref().map(|c| (d.item, c.corrected().clone())))
        .collect();
    let mut fragments: HashMap<ItemRef, String> = HashMap::new();
    let mut checked = 0_usize;
    for released in &run.released {
        let frame = run.raw(released.id);
        let carries_corrected = frame.carries.iter().any(|c| corrected.contains_key(&c.item));
        if !released.rewritten && !Arc::ptr_eq(&released.bytes, &frame.raw) {
            return Err(
                format!("{name}: {} unchanged but not the raw allocation", frame.id).into(),
            );
        }
        if !carries_corrected {
            if released.rewritten {
                return Err(format!(
                    "{name}: {} carries no corrected item but was rewritten",
                    frame.id
                )
                .into());
            }
            continue;
        }
        let payload = frame_payload(frame, &released.bytes)
            .ok_or_else(|| format!("{name}: {} does not decode after rewriting", frame.id))?;
        for carried in &frame.carries {
            let Some(item) = corrected.get(&carried.item) else {
                continue;
            };
            let (content, value) = content_of(item);
            let last = carried.pointer.rsplit('/').next().unwrap_or_default();
            match carried.role {
                RepresentationRole::Delta => {
                    if let Some(fragment) =
                        payload.pointer(&carried.pointer).and_then(|v| v.as_str())
                    {
                        fragments.entry(carried.item).or_default().push_str(fragment);
                    }
                }
                RepresentationRole::Echo => {
                    let field = match &item.body {
                        ItemBody::ToolCall(call) => match call.input {
                            ToolInput::Json(_) => "arguments",
                            ToolInput::Freeform { .. } => "input",
                        },
                        ItemBody::Text(_) => "text",
                    };
                    if let Some(echoed) = payload.pointer(&format!("{}/{field}", carried.pointer)) {
                        if echoed.as_str() != Some(content.as_str()) {
                            return Err(format!(
                                "{name}: {} echo of {} is {echoed}",
                                frame.id, carried.item
                            )
                            .into());
                        }
                        checked += 1;
                    }
                }
                RepresentationRole::Start => {}
                _ if CONTENT_FIELDS.contains(&last) => {
                    let copy = payload
                        .pointer(&carried.pointer)
                        .ok_or_else(|| format!("{name}: {} lost {}", frame.id, carried.pointer))?;
                    let equal = if value {
                        serde_json::from_str::<serde_json::Value>(&content).ok().as_ref()
                            == Some(copy)
                    } else {
                        copy.as_str() == Some(content.as_str())
                    };
                    if !equal {
                        return Err(format!(
                            "{name}: {} copy at {} is {copy}",
                            frame.id, carried.pointer
                        )
                        .into());
                    }
                    checked += 1;
                }
                _ => {}
            }
        }
    }
    for (item, concatenated) in fragments {
        let (content, _) = content_of(&corrected[&item]);
        if concatenated != content {
            return Err(
                format!("{name}: fragments of {item} concatenate to {concatenated:?}").into(),
            );
        }
        checked += 1;
    }
    if !corrected.is_empty() && checked == 0 {
        return Err(format!("{name}: no corrected representation was checked").into());
    }
    Ok(())
}

/// Parse the released bytes again: the same frames with the same item
/// correlation, every corrected item exactly as committed, every other item
/// exactly as the provider sent it, the same lifecycle and usage events, and
/// no failure or conflict.
fn assert_reparses_to_decisions(body: &Body, run: &Run) -> TestResult {
    let name = &body.name;
    let events = reparse(body, &run.output());
    for event in &events {
        if matches!(
            event,
            AssemblyEvent::ItemFailed(_)
                | AssemblyEvent::RepresentationConflict { .. }
                | AssemblyEvent::StreamFailed(_)
        ) {
            return Err(format!("{name}: re-parse reported {event:?}").into());
        }
    }
    let frames: Vec<&FrameRecord> = events
        .iter()
        .filter_map(|event| match event {
            AssemblyEvent::Frame(frame) => Some(frame),
            _ => None,
        })
        .collect();
    if frames.len() != run.frames.len()
        || frames.iter().zip(&run.frames).any(|(again, first)| {
            again.id != first.id || again.kind != first.kind || again.carries != first.carries
        })
    {
        return Err(format!("{name}: re-parsed frames or their item correlation changed").into());
    }
    let side_events = |events: &[AssemblyEvent]| -> Vec<String> {
        events
            .iter()
            .filter(|event| matches!(event, AssemblyEvent::Lifecycle(_) | AssemblyEvent::Usage(_)))
            .map(|event| format!("{event:?}"))
            .collect()
    };
    if side_events(&events) != side_events(&run.events) {
        return Err(format!("{name}: lifecycle or usage changed").into());
    }
    let again = completed(&events);
    let first = run.completed();
    if again.len() != first.len() {
        return Err(format!(
            "{name}: {} items re-parsed, {} expected",
            again.len(),
            first.len()
        )
        .into());
    }
    for (item, original) in again.iter().zip(&first) {
        let decision = run.decision(original.item_ref);
        let expected = match &decision.correction {
            Some(correction) => correction.corrected().clone(),
            None => original.clone(),
        };
        let shape = |item: &LogicalItem| -> Vec<(FrameId, RepresentationRole, String)> {
            item.representations
                .iter()
                .map(|r| (r.frame, r.role, r.pointer.clone()))
                .collect()
        };
        if item.item_ref != expected.item_ref
            || item.identity != expected.identity
            || item.body != expected.body
            || shape(item) != shape(&expected)
        {
            return Err(format!("{name}: re-parsed {item:#?}\nexpected {expected:#?}").into());
        }
        let digest = ItemDigest::compute(&digest_key(), item.format, &item.identity, &item.body);
        if decision.delivered_digest != Some(digest) {
            return Err(format!(
                "{name}: delivered digest of {} does not match",
                item.item_ref
            )
            .into());
        }
    }
    Ok(())
}

/// For a JSON body: the output is the input with exactly the corrected
/// items' content value spans replaced — every complete copy by the
/// content, and the streamed fragments of a Gemini text run inside a
/// `streamGenerateContent` array by one character each after a first
/// fragment carrying the rest — so every other byte is preserved.
fn assert_json_changes_confined(body: &Body, run: &Run) -> TestResult {
    let mut splices: Vec<(usize, usize, String)> = Vec::new();
    for decision in &run.decisions {
        let Some(correction) = &decision.correction else {
            continue;
        };
        let item = correction.corrected();
        let (content, value) = content_of(item);
        // A Gemini text run spreads its content so no part is empty: each
        // later part carries one character and the first part the rest.
        let deltas = item
            .representations
            .iter()
            .filter(|r| r.role == RepresentationRole::Delta)
            .count();
        let spread = item.format == WireFormat::GeminiGenerateContent && item.text().is_some();
        let mut pieces: Vec<String> = if spread && deltas > 1 {
            let chars: Vec<char> = content.chars().collect();
            let head = chars.len() - (deltas - 1);
            std::iter::once(chars[..head].iter().collect())
                .chain(chars[head..].iter().map(|c| c.to_string()))
                .collect()
        } else {
            std::iter::once(content.clone())
                .chain(std::iter::repeat_n(String::new(), deltas))
                .collect()
        };
        pieces.reverse();
        for repr in &item.representations {
            let last = repr.pointer.rsplit('/').next().unwrap_or_default();
            let text = match repr.role {
                RepresentationRole::Start => continue,
                RepresentationRole::Delta => {
                    serde_json::to_string(&pieces.pop().ok_or("more deltas than pieces")?)?
                }
                _ if !CONTENT_FIELDS.contains(&last) => continue,
                _ if value => content.clone(),
                _ => serde_json::to_string(&content)?,
            };
            let span = repr.value_span.ok_or("JSON representation without a span")?;
            splices.push((span.start as usize, span.end as usize, text));
        }
    }
    splices.sort();
    splices.dedup();
    let mut expected = body.input.clone();
    for (start, end, text) in splices.iter().rev() {
        let _replaced: Vec<u8> = expected.splice(*start..*end, text.bytes()).collect();
    }
    if run.output() != expected || splices.is_empty() {
        return Err(format!(
            "{}: JSON changes are not confined to the content spans",
            body.name
        )
        .into());
    }
    Ok(())
}

// ------------------------------------------------------------------ logging

/// Every test finishes in seconds; the deadline only separates a pipeline
/// or framer that no longer advances from a slow host.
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

// ---------------------------------------------------------- body variants

/// Unknown events, comments, and `retry:` blocks between the provider's own
/// events. Each unknown payload is one the decoder classifies as
/// `UnknownEvent` for that format.
fn with_unknown_events(body: &Body) -> Body {
    let terminator = if body.input.windows(2).any(|w| w == b"\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let unknown = match body.format {
        WireFormat::OpenAiChatCompletions | WireFormat::GeminiGenerateContent => {
            "\"x-future keep-alive\""
        }
        WireFormat::OpenAiResponses => {
            "{\"type\":\"response.x_future_event\",\"sequence_number\":0,\"payload\":{\"kept\":true}}"
        }
        WireFormat::AnthropicMessages => {
            "{\"type\":\"x_future_event\",\"payload\":{\"kept\":true}}"
        }
    };
    let text = String::from_utf8(body.input.clone()).expect("UTF-8 body");
    let blank = format!("{terminator}{terminator}");
    let mut out = String::new();
    for (index, block) in text.split(&blank).filter(|block| !block.is_empty()).enumerate() {
        out.push_str(block);
        out.push_str(&blank);
        match index % 3 {
            0 => out.push_str(&format!(
                "event: x-future{terminator}data: {unknown}{terminator}{terminator}"
            )),
            1 => out.push_str(&format!(": keep-alive comment{terminator}{terminator}")),
            _ => out.push_str(&format!("retry: 1500{terminator}{terminator}")),
        }
    }
    Body {
        name: format!("{}+unknown", body.name),
        format: body.format,
        transport: body.transport,
        input: out.into_bytes(),
    }
}

/// Unknown top-level members and unknown output items in a JSON body.
fn with_unknown_json(body: &Body) -> Body {
    let mut text = String::from_utf8(body.input.clone()).expect("UTF-8 body");
    let unknown_member = "\"x_future\":{\"kept\":[1,{\"a\":\"b\"}]},";
    match body.format {
        WireFormat::OpenAiResponses => {
            text = text.replacen(
                "\"output\":[",
                "\"output\":[{\"type\":\"x_future_item\",\"id\":\"xf_1\",\"payload\":{}},",
                1,
            );
        }
        WireFormat::AnthropicMessages => {
            text = text.replacen(
                "\"content\":[",
                "\"content\":[{\"type\":\"x_future_block\",\"data\":\"kept\"},",
                1,
            );
        }
        _ => {}
    }
    if let Some(rest) = text.strip_prefix('{') {
        text = format!("{{{unknown_member}{rest}");
    } else if let Some(rest) = text.strip_prefix('[') {
        text = format!("[{{{}}},{rest}", unknown_member.trim_end_matches(','));
    }
    Body {
        name: format!("{}+unknown", body.name),
        format: body.format,
        transport: body.transport,
        input: text.into_bytes(),
    }
}

/// Every event re-emitted with its JSON pretty-printed across several
/// `data` lines (alternating `data:` and `data: ` prefixes), an `id:` line
/// and a comment between them, CRLF terminators, and a leading BOM.
fn with_multiline_data(body: &Body) -> Body {
    let text = String::from_utf8(body.input.clone()).expect("UTF-8 body");
    let normalized = text.replace("\r\n", "\n");
    let mut out = String::from("\u{feff}");
    for (index, block) in normalized.split("\n\n").filter(|block| !block.is_empty()).enumerate() {
        for line in block.split('\n') {
            let parsed = line
                .strip_prefix("data: ")
                .and_then(|data| serde_json::from_str::<serde_json::Value>(data).ok());
            if let Some(value) = parsed {
                let pretty = serde_json::to_string_pretty(&value).expect("pretty JSON");
                for (number, part) in pretty.lines().enumerate() {
                    if number == 1 {
                        out.push_str(&format!("id: {index}\r\n: between data lines\r\n"));
                    }
                    let prefix = if number % 2 == 0 { "data:" } else { "data: " };
                    out.push_str(prefix);
                    out.push_str(part);
                    out.push_str("\r\n");
                }
            } else {
                out.push_str(line);
                out.push_str("\r\n");
            }
        }
        out.push_str("\r\n");
    }
    Body {
        name: format!("{}+multiline", body.name),
        format: body.format,
        transport: body.transport,
        input: out.into_bytes(),
    }
}

fn is_unknown(frame: &FrameRecord) -> bool {
    matches!(
        frame.kind,
        FrameKind::UnknownEvent { .. } | FrameKind::Comment
    )
}

// ================================================================== tests

/// An unchanged known or unknown item preserves raw bytes or frames when
/// possible and never drops an unknown event: every M2a format, JSON and
/// SSE, the same bodies over HTTP/2 DATA frames, and OpenAI Responses over
/// WebSocket messages.
#[test]
fn test_unchanged_item_uses_lossless_fast_path() {
    run_logged("test_unchanged_item_uses_lossless_fast_path", |log| {
        let mut rng = SplitMix(0x00A5_7E57_F4A6_0B02);
        let mut bodies = corpus();
        bodies.push(Body {
            name: "anthropic_messages_max_tokens.sse".to_owned(),
            format: WireFormat::AnthropicMessages,
            transport: Transport::Sse,
            input: include_bytes!("fixtures/anthropic_messages_max_tokens.sse").to_vec(),
        });
        let variants: Vec<Body> = bodies
            .iter()
            .map(|body| match body.transport {
                Transport::Sse | Transport::WebSocket => with_unknown_events(body),
                Transport::Json => with_unknown_json(body),
            })
            .collect();
        bodies.extend(variants);
        let unchanged = [
            (
                "idempotent",
                pipeline(
                    PipelineMode::Correct,
                    FallbackPolicy::Passthrough,
                    vec![stage(
                        Arc::new(Idempotent),
                        "idempotent",
                        FallbackPolicy::Passthrough,
                    )],
                ),
            ),
            (
                "noop",
                pipeline(
                    PipelineMode::Enforce,
                    FallbackPolicy::Block,
                    vec![stage(Arc::new(Noop), "noop", FallbackPolicy::Block)],
                ),
            ),
            (
                "out-of-scope",
                correcting(Arc::new(|_: &LogicalItem| false)),
            ),
        ];
        let mut runs = 0_usize;
        for body in &bodies {
            for (label, pipeline) in &unchanged {
                let reference = drive(body, &[], pipeline, Settle::Immediately);
                assert_lossless_fast_path(&body.name, &reference, &body.input)?;
                let items = reference.completed();
                if reference.decisions.len() != items.len()
                    || reference.decisions.iter().any(|d| {
                        d.kind != DecisionKind::Unchanged
                            || d.disposition != Disposition::Original
                            || d.delivered_digest != Some(d.original_digest)
                    })
                {
                    return Err(format!(
                        "{}/{label}: unchanged items were not decided unchanged",
                        body.name
                    )
                    .into());
                }
                if body.name.contains("+unknown") && body.transport == Transport::Sse {
                    let unknown = reference.frames.iter().filter(|frame| is_unknown(frame)).count();
                    if unknown < 3 {
                        return Err(format!("{}: only {unknown} unknown frames", body.name).into());
                    }
                }
                let cuts = if *label == "idempotent" {
                    partitions(&body.input, &reference.frames, 1, 8, &mut rng)
                } else {
                    vec![random_cuts(&mut rng, body.input.len())]
                };
                for cuts in &cuts {
                    let run = drive(body, cuts, pipeline, Settle::Immediately);
                    assert_lossless_fast_path(&body.name, &run, &body.input)?;
                    if run.decisions != reference.decisions {
                        return Err(format!(
                            "{}/{label}: cuts {cuts:?} changed the decisions",
                            body.name
                        )
                        .into());
                    }
                }
                runs += cuts.len() + 1;
            }
            writeln!(
                log,
                "{}: {} bytes lossless under every pipeline",
                body.name,
                body.input.len()
            )?;
        }

        // In a response that does correct one item, every frame of every
        // other known, opaque, or unknown item, every unknown event, and
        // every comment is still the identical raw allocation.
        for body in bodies
            .iter()
            .filter(|body| body.transport == Transport::Sse && !body.name.contains("max_tokens"))
        {
            let first_tool = Arc::new(AtomicUsize::new(usize::MAX));
            let chosen = first_tool.clone();
            let filter: Filter = Arc::new(move |item| {
                if item.tool_call().is_none() {
                    return false;
                }
                let _ = chosen.compare_exchange(
                    usize::MAX,
                    item.item_ref.0 as usize,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
                chosen.load(Ordering::SeqCst) == item.item_ref.0 as usize
            });
            let run = drive(body, &[], &correcting(filter), Settle::Immediately);
            let corrected: BTreeSet<ItemRef> = run
                .decisions
                .iter()
                .filter(|d| d.correction.is_some())
                .map(|d| d.item)
                .collect();
            if corrected.len() != 1 {
                return Err(format!("{}: corrected {corrected:?}", body.name).into());
            }
            assert_in_order(&body.name, &run)?;
            let mut raw_frames = 0;
            for released in &run.released {
                let frame = run.raw(released.id);
                let touches = frame.carries.iter().any(|c| corrected.contains(&c.item));
                if !touches {
                    if released.rewritten || !Arc::ptr_eq(&released.bytes, &frame.raw) {
                        return Err(format!(
                            "{}: {} of an unchanged item was rewritten",
                            body.name, frame.id
                        )
                        .into());
                    }
                    raw_frames += 1;
                }
            }
            if run.released.len() != run.frames.len() || raw_frames == 0 {
                return Err(format!("{}: frames lost or none on the fast path", body.name).into());
            }
            let unknown_kept = run.frames.iter().filter(|frame| is_unknown(frame)).all(|frame| {
                run.released
                    .iter()
                    .any(|r| r.id == frame.id && Arc::ptr_eq(&r.bytes, &frame.raw))
            });
            if !unknown_kept {
                return Err(
                    format!("{}: an unknown event was not passed through", body.name).into(),
                );
            }
            assert_every_representation_rewritten(&body.name, &run)?;
            assert_reparses_to_decisions(body, &run)?;
            writeln!(
                log,
                "{}: {raw_frames} of {} frames raw beside one corrected item",
                body.name,
                run.frames.len()
            )?;
        }
        // In a JSON body, the one frame is rewritten only inside the
        // corrected content spans; unknown members and items are kept.
        for body in bodies.iter().filter(|body| body.transport == Transport::Json) {
            let run = drive(body, &[], &correcting(tools_only()), Settle::Immediately);
            assert_json_changes_confined(body, &run)?;
            assert_reparses_to_decisions(body, &run)?;
            if body.name.contains("+unknown")
                && !run.output().windows(9).any(|w| w == b"x_future\"")
            {
                return Err(format!("{}: unknown JSON members were dropped", body.name).into());
            }
        }
        runs += http2_fast_path(&bodies, &unchanged, &mut rng, log)?;
        runs += websocket_fast_path(&unchanged, &mut rng, log)?;
        writeln!(log, "total fast-path runs: {runs}")?;
        Ok(())
    });
}

/// No plugin and a no-op plugin: the off-path pipelines.
fn off_path() -> [(&'static str, DecisionPipeline); 2] {
    [
        (
            "no plugin",
            pipeline(
                PipelineMode::Correct,
                FallbackPolicy::Passthrough,
                Vec::new(),
            ),
        ),
        (
            "no-op plugin",
            pipeline(
                PipelineMode::Correct,
                FallbackPolicy::Passthrough,
                vec![stage(Arc::new(Noop), "noop", FallbackPolicy::Passthrough)],
            ),
        ),
    ]
}

/// A Responses SSE body whose first event is a 40 KiB unknown event, so its
/// frame exceeds the 16 KiB minimum HTTP/2 maximum frame size and the sink
/// must re-chunk it.
fn with_large_event(body: &Body) -> Body {
    let large = format!(
        "event: response.x_future_event\ndata: {{\"type\":\"response.x_future_event\",\"payload\":\"{}\"}}\n\n",
        "x".repeat(40 * 1024)
    );
    let mut input = large.into_bytes();
    input.extend_from_slice(&body.input);
    Body {
        name: format!("{}+large", body.name),
        format: body.format,
        transport: body.transport,
        input,
    }
}

/// The HTTP/2 half of the fast path: every body under every unchanged
/// pipeline, with no plugin, and with a no-op plugin, served in DATA frames
/// split at frame boundaries and at random, ending with `END_STREAM` or
/// trailers, and the item corrected beside unchanged ones.
fn http2_fast_path(
    bodies: &[Body],
    unchanged: &[(&'static str, DecisionPipeline)],
    rng: &mut SplitMix,
    log: &mut File,
) -> Result<usize, Box<dyn Error>> {
    let off = off_path();
    let pipelines: Vec<&(&'static str, DecisionPipeline)> = off.iter().chain(unchanged).collect();
    let mut bodies = bodies.to_vec();
    bodies.push(with_large_event(&body_named("openai_responses_tools.sse")));
    let mut runs = 0;
    for (index, body) in bodies.iter().enumerate() {
        let frames = drive(body, &[], &off[0].1, Settle::Immediately).frames;
        let mut splits: Vec<Vec<usize>> = vec![
            Vec::new(),
            frames
                .iter()
                .map(|f| f.span.end as usize)
                .filter(|&c| c < body.input.len())
                .collect(),
        ];
        splits.extend((0..2).map(|_| random_cuts(rng, body.input.len())));
        for (label, pipeline) in &pipelines {
            for (number, cuts) in splits.iter().enumerate() {
                let with_trailers = (index + number) % 2 == 0;
                let name = format!("{} over HTTP/2 ({label}, split {number})", body.name);
                let h2 = drive_h2(body, cuts, pipeline, with_trailers, 0);
                assert_http2_fast_path(&name, body, &h2, with_trailers)?;
                runs += 1;
            }
        }
        if body.name.ends_with("+large") {
            let h2 = drive_h2(body, &[], &off[0].1, false, 0);
            let largest = h2.run.frames.iter().map(|f| f.raw.len()).max().unwrap_or(0);
            let data = h2.sent.iter().filter(|f| matches!(f, Http2Frame::Data { .. })).count();
            if largest <= Http2ResponseSink::DEFAULT_MAX_FRAME_SIZE as usize
                || data <= h2.run.frames.len()
            {
                return Err(format!("{}: no frame was re-chunked", body.name).into());
            }
        }
        writeln!(
            log,
            "{} over HTTP/2: lossless under {} pipelines",
            body.name,
            pipelines.len()
        )?;
    }
    // A corrected item beside unchanged ones: unrelated frames stay
    // zero-copy slices of the provider allocation, and the downstream
    // client reads the rewriter's exact output.
    for body in bodies
        .iter()
        .filter(|b| b.transport == Transport::Sse && !b.name.contains("max_tokens"))
    {
        let h2 = drive_h2(body, &[], &correcting(tools_only()), true, 0);
        assert_every_representation_rewritten(&body.name, &h2.run)?;
        assert_reparses_to_decisions(body, &h2.run)?;
        for released in h2.run.released.iter().filter(|r| !r.rewritten) {
            if !Arc::ptr_eq(&released.bytes, &h2.run.raw(released.id).raw) {
                return Err(format!("{}: {} left the fast path", body.name, released.id).into());
            }
        }
        let data: Vec<u8> = h2
            .received
            .iter()
            .flat_map(|wire| match wire {
                Wire::Data(data) => data.to_vec(),
                _ => Vec::new(),
            })
            .collect();
        if data != h2.run.output() || h2.received.last() != Some(&Wire::Trailers(trailers())) {
            return Err(format!("{}: HTTP/2 client output differs", body.name).into());
        }
        runs += 1;
    }
    Ok(runs)
}

/// The WebSocket half of the fast path: both Responses fixtures as text
/// messages, also with unknown events and pings and pongs between them,
/// under every unchanged pipeline, with no plugin, and with a no-op plugin.
fn websocket_fast_path(
    unchanged: &[(&'static str, DecisionPipeline)],
    rng: &mut SplitMix,
    log: &mut File,
) -> Result<usize, Box<dyn Error>> {
    let off = off_path();
    let pipelines: Vec<&(&'static str, DecisionPipeline)> = off.iter().chain(unchanged).collect();
    let mut runs = 0;
    for name in [
        "openai_responses_tools.sse",
        "openai_responses_interleaved.sse",
    ] {
        let body = body_named(name);
        let plain = websocket_messages(&body);
        let mut noisy = Vec::new();
        for (index, message) in plain.iter().enumerate() {
            noisy.push(message.clone());
            match index % 3 {
                0 => noisy.push(Message::text(
                    r#"{"type":"response.x_future_event","sequence_number":0,"payload":{"kept":true}}"#,
                )),
                1 => noisy.push(Message::Ping(b"keepalive".to_vec())),
                _ => noisy.push(Message::Pong(Vec::new())),
            }
        }
        // The terminal event must stay last: move it behind the noise.
        if let Some(position) = noisy
            .iter()
            .position(|m| m.to_text().is_ok_and(|t| t.contains("\"response.completed\"")))
        {
            let terminal = noisy.remove(position);
            noisy.push(terminal);
        }
        for (variant, messages) in [("plain", &plain), ("unknown+control", &noisy)] {
            for (label, pipeline) in &pipelines {
                let label = format!("{name} over WebSocket ({variant}, {label})");
                let ws = drive_ws(WireFormat::OpenAiResponses, messages, pipeline, rng);
                assert_websocket_fast_path(&label, &ws)?;
                if variant != "plain" {
                    let unknown = ws
                        .run
                        .frames
                        .iter()
                        .filter(|f| matches!(f.kind, FrameKind::UnknownEvent { .. }))
                        .count();
                    let control =
                        ws.run.frames.iter().filter(|f| f.kind == FrameKind::Control).count();
                    if unknown == 0 || control == 0 {
                        return Err(format!(
                            "{label}: {unknown} unknown, {control} control frames"
                        )
                        .into());
                    }
                }
                runs += 1;
            }
        }
        // One corrected item beside unchanged ones: every other message is
        // the identical allocation; the corrected messages re-parse to the
        // committed item.
        let ws = drive_ws(
            WireFormat::OpenAiResponses,
            &noisy,
            &correcting(tools_only()),
            rng,
        );
        let corrected = ws.run.decisions.iter().filter(|d| d.correction.is_some()).count();
        if corrected == 0 || ws.received != ws.sent {
            return Err(format!("{name}: nothing corrected over WebSocket").into());
        }
        for (released, message) in ws.run.released.iter().zip(&ws.sent) {
            let raw = ws.run.raw(released.id);
            if released.rewritten {
                if !message.is_text()
                    || raw.carrier != FrameCarrier::Message(ah_active_proxy::MessageKind::Text)
                {
                    return Err(format!("{name}: {} changed its message kind", released.id).into());
                }
            } else if !Arc::ptr_eq(&released.bytes, &raw.raw) {
                return Err(format!("{name}: {} left the fast path", released.id).into());
            }
        }
        runs += 1;
        writeln!(
            log,
            "{name} over WebSocket: lossless under {} pipelines",
            pipelines.len()
        )?;
    }
    Ok(runs)
}

/// With no plugin or a no-op plugin the output is byte-identical to the
/// input for every fixture under every split.
#[test]
fn off_path_output_is_byte_identical_for_every_fixture_and_split() {
    run_logged(
        "off_path_output_is_byte_identical_for_every_fixture_and_split",
        |log| {
            let mut rng = SplitMix(0x00A5_7E57_0FF0_0B02);
            let empty = pipeline(
                PipelineMode::Correct,
                FallbackPolicy::Passthrough,
                Vec::new(),
            );
            let noop = pipeline(
                PipelineMode::Correct,
                FallbackPolicy::Passthrough,
                vec![stage(Arc::new(Noop), "noop", FallbackPolicy::Passthrough)],
            );
            let mut total = 0_usize;
            for body in corpus() {
                for (label, pipeline) in [("no plugin", &empty), ("no-op plugin", &noop)] {
                    let reference = drive(&body, &[], pipeline, Settle::Immediately);
                    assert_lossless_fast_path(&body.name, &reference, &body.input)?;
                    let cuts = partitions(&body.input, &reference.frames, 3, 24, &mut rng);
                    for cuts in &cuts {
                        let run = drive(&body, cuts, pipeline, Settle::Immediately);
                        assert_lossless_fast_path(&body.name, &run, &body.input)?;
                    }
                    total += cuts.len();
                    writeln!(
                        log,
                        "{} ({label}): {} partitions byte-identical",
                        body.name,
                        cuts.len()
                    )?;
                }
            }
            writeln!(log, "total off-path partitions: {total}")?;
            Ok(())
        },
    );
}

/// A corrected tool call (and text item) has every representation rewritten
/// consistently in each format; re-parsing yields exactly the corrected
/// items; unrelated frames are byte-identical.
#[test]
fn corrected_items_rewrite_every_representation_in_each_format() {
    run_logged(
        "corrected_items_rewrite_every_representation_in_each_format",
        |log| {
            let mut bodies = corpus();
            bodies.extend(
                corpus()
                    .iter()
                    .filter(|b| b.transport == Transport::Sse && !b.name.contains("code_assist"))
                    .map(with_multiline_data),
            );
            for body in &bodies {
                let run = drive(body, &[], &correcting(all_items()), Settle::Immediately);
                let items = run.completed();
                if items.is_empty() || run.decisions.len() != items.len() {
                    return Err(format!(
                        "{}: {} decisions for {} items",
                        body.name,
                        run.decisions.len(),
                        items.len()
                    )
                    .into());
                }
                for decision in &run.decisions {
                    let correction = decision
                        .correction
                        .as_ref()
                        .ok_or_else(|| format!("{}: {:?} not corrected", body.name, decision))?;
                    if decision.kind != DecisionKind::Corrected
                        || decision.disposition != Disposition::Corrected
                        || decision.host_failure.is_some()
                        || decision.delivered_digest != Some(correction.corrected_digest())
                        || correction.original_digest() == correction.corrected_digest()
                        || correction.revision() != CandidateRevision(1)
                        || correction.original().body == correction.corrected().body
                        || correction.original().identity != correction.corrected().identity
                    {
                        return Err(
                            format!("{}: inconsistent decision {decision:#?}", body.name).into(),
                        );
                    }
                }
                if run.held != 0 || run.released.len() != run.frames.len() {
                    return Err(
                        format!("{}: frames held after every item settled", body.name).into(),
                    );
                }
                assert_in_order(&body.name, &run)?;
                assert_every_representation_rewritten(&body.name, &run)?;
                assert_reparses_to_decisions(body, &run)?;
                if body.transport == Transport::Json {
                    assert_json_changes_confined(body, &run)?;
                }
                let rewritten = run.released.iter().filter(|frame| frame.rewritten).count();
                writeln!(
                    log,
                    "{}: {} items corrected, {rewritten} of {} frames rewritten",
                    body.name,
                    run.decisions.len(),
                    run.frames.len()
                )?;
            }
            Ok(())
        },
    );
}

/// The corrected output and every decision are invariant to how the
/// provider bytes were split.
#[test]
fn corrected_output_is_invariant_under_arbitrary_fragmentation() {
    run_logged(
        "corrected_output_is_invariant_under_arbitrary_fragmentation",
        |log| {
            let mut rng = SplitMix(0x00A5_7E57_C0DE_0B02);
            let pipeline = correcting(all_items());
            let mut total = 0_usize;
            for body in corpus() {
                let reference = drive(&body, &[], &pipeline, Settle::Immediately);
                let output = reference.output();
                if output == body.input {
                    return Err(format!("{}: nothing was corrected", body.name).into());
                }
                let cuts = partitions(&body.input, &reference.frames, 1, 24, &mut rng);
                for cuts in &cuts {
                    let run = drive(&body, cuts, &pipeline, Settle::Immediately);
                    if run.output() != output || run.decisions != reference.decisions {
                        return Err(format!(
                            "{}: cuts {cuts:?} changed the corrected output",
                            body.name
                        )
                        .into());
                    }
                }
                total += cuts.len();
                writeln!(
                    log,
                    "{}: {} partitions yield identical corrected bytes",
                    body.name,
                    cuts.len()
                )?;
            }
            writeln!(log, "total corrected partitions: {total}")?;
            Ok(())
        },
    );
}

/// A later stage's failure leaves no trace of earlier stages' mutations:
/// the provider-original bytes are released (or nothing of the item, under
/// a block policy), every stage and digest is still recorded, and no
/// intermediate candidate is ever released.
#[test]
fn later_stage_failure_rolls_back_every_candidate() {
    run_logged("later_stage_failure_rolls_back_every_candidate", |log| {
        for fixture in FIXTURES {
            let body = fixture_body(fixture);
            for failure in FAILURES {
                for policy in [FallbackPolicy::Passthrough, FallbackPolicy::Block] {
                    let stages = vec![
                        stage(
                            Corrector::new("zqalpha", tools_only()),
                            "zqalpha",
                            FallbackPolicy::Passthrough,
                        ),
                        stage(
                            Corrector::new("zqbeta", tools_only()),
                            "zqbeta",
                            FallbackPolicy::Passthrough,
                        ),
                        stage(
                            Arc::new(Failing {
                                failure,
                                filter: tools_only(),
                            }),
                            "zqgamma",
                            policy,
                        ),
                    ];
                    let pipeline =
                        pipeline(PipelineMode::Correct, FallbackPolicy::Passthrough, stages);
                    let run = drive(&body, &[], &pipeline, Settle::Immediately);
                    let label = format!("{}/{failure:?}/{policy:?}", body.name);
                    let output = run.output();
                    for marker in [&b"zqalpha"[..], b"zqbeta", b"zqgamma"] {
                        if output.windows(marker.len()).any(|w| w == marker) {
                            return Err(
                                format!("{label}: an intermediate candidate was released").into()
                            );
                        }
                    }
                    let blocked = matches!(failure, Failure::Block)
                        || policy == FallbackPolicy::Block
                            && matches!(
                                failure,
                                Failure::PluginError
                                    | Failure::Stale
                                    | Failure::WrongDigest
                                    | Failure::UndeclaredRule
                            );
                    let expected_kind = match failure {
                        Failure::Ambiguous => DecisionKind::Ambiguous,
                        Failure::InvalidUnrepairable => DecisionKind::InvalidUnrepairable,
                        Failure::Block => DecisionKind::Blocked,
                        _ => DecisionKind::EngineError,
                    };
                    for item in run.completed() {
                        let decision = run.decision(item.item_ref);
                        if item.tool_call().is_none() {
                            if decision.kind != DecisionKind::Unchanged {
                                return Err(format!("{label}: text item {decision:?}").into());
                            }
                            continue;
                        }
                        let (disposition, delivered) = if blocked {
                            (Disposition::Blocked, None)
                        } else {
                            (Disposition::Original, Some(decision.original_digest))
                        };
                        if decision.kind != expected_kind
                            || decision.disposition != disposition
                            || decision.delivered_digest != delivered
                            || decision.correction.is_some()
                            || decision.stages.len() != 3
                        {
                            return Err(format!("{label}: {decision:#?}").into());
                        }
                        let [first, second, third] = &decision.stages[..] else {
                            return Err(
                                format!("{label}: stage records {:?}", decision.stages).into()
                            );
                        };
                        let (StageResult::Applied(a), StageResult::Applied(b)) =
                            (&first.result, &second.result)
                        else {
                            return Err(format!(
                                "{label}: earlier stages were not applied: {:?}",
                                decision.stages
                            )
                            .into());
                        };
                        if a.output_revision != CandidateRevision(1)
                            || b.input_revision != CandidateRevision(1)
                            || b.output_revision != CandidateRevision(2)
                            || second.input_digest != a.output_digest
                            || third.input_revision != CandidateRevision(2)
                            || third.input_digest != b.output_digest
                            || first.input_digest != decision.original_digest
                            || third.stage != StageOrdinal(2)
                        {
                            return Err(
                                format!("{label}: stage provenance {:?}", decision.stages).into()
                            );
                        }
                        let typed = match (failure, &third.result) {
                            (Failure::PluginError, StageResult::PluginError { reason }) => {
                                reason == "crashed"
                            }
                            (
                                Failure::Stale,
                                StageResult::Rejected(ProposalRejection::StaleRevision {
                                    current,
                                    proposed,
                                }),
                            ) => {
                                *current == CandidateRevision(2)
                                    && *proposed == CandidateRevision(0)
                            }
                            (
                                Failure::WrongDigest,
                                StageResult::Rejected(
                                    ProposalRejection::PreconditionDigestMismatch {
                                        current,
                                        proposed,
                                    },
                                ),
                            ) => {
                                *current == b.output_digest && *proposed == decision.original_digest
                            }
                            (
                                Failure::UndeclaredRule,
                                StageResult::Rejected(ProposalRejection::UndeclaredRule { rule }),
                            ) => rule.rule_id == "undeclared",
                            (Failure::Ambiguous, StageResult::Ambiguous { .. })
                            | (
                                Failure::InvalidUnrepairable,
                                StageResult::InvalidUnrepairable { .. },
                            )
                            | (Failure::Block, StageResult::Blocked { .. }) => true,
                            _ => false,
                        };
                        if !typed {
                            return Err(format!("{label}: third stage {:?}", third.result).into());
                        }
                    }
                    if blocked {
                        // Nothing of a blocked item is released: every frame
                        // released is a raw frame that carries no tool call,
                        // and the frames from the first blocked one on stay
                        // withheld.
                        let tools: BTreeSet<ItemRef> = run
                            .completed()
                            .iter()
                            .filter(|i| i.tool_call().is_some())
                            .map(|i| i.item_ref)
                            .collect();
                        for released in &run.released {
                            let frame = run.raw(released.id);
                            if released.rewritten
                                || !Arc::ptr_eq(&released.bytes, &frame.raw)
                                || frame.carries.iter().any(|c| tools.contains(&c.item))
                            {
                                return Err(format!(
                                    "{label}: {} of a blocked item was released",
                                    frame.id
                                )
                                .into());
                            }
                        }
                        if run.held == 0 || !body.input.starts_with(&output) {
                            return Err(format!("{label}: blocked frames were not withheld").into());
                        }
                    } else {
                        assert_lossless_fast_path(&label, &run, &body.input)?;
                    }
                }
            }
            writeln!(
                log,
                "{}: every failure kind rolled back atomically",
                body.name
            )?;
        }
        Ok(())
    });
}

/// While a later stage is still evaluating, nothing of the item — and no
/// intermediate candidate — is released; a failure then releases exactly
/// the provider bytes, and dropping the pending evaluation (cancellation)
/// commits nothing.
#[test]
fn pending_transactions_expose_no_intermediate_candidate() {
    run_logged(
        "pending_transactions_expose_no_intermediate_candidate",
        |log| {
            for name in [
                "openai_responses_tools.sse",
                "anthropic_messages_tools.json",
                "openai_chat_interleaved.sse",
            ] {
                let body = body_named(name);
                for cancel in [false, true] {
                    let open = Arc::new(AtomicBool::new(false));
                    let polls = Arc::new(AtomicUsize::new(0));
                    let stages = vec![
                        stage(
                            Corrector::new("zqalpha", tools_only()),
                            "zqalpha",
                            FallbackPolicy::Passthrough,
                        ),
                        stage(
                            Arc::new(Gated {
                                inner: Corrector::new("zqbeta", tools_only()),
                                open: open.clone(),
                                polls: polls.clone(),
                            }),
                            "zqbeta",
                            FallbackPolicy::Passthrough,
                        ),
                        stage(
                            Arc::new(Failing {
                                failure: Failure::PluginError,
                                filter: tools_only(),
                            }),
                            "zqgamma",
                            FallbackPolicy::Passthrough,
                        ),
                    ];
                    let pipeline =
                        pipeline(PipelineMode::Correct, FallbackPolicy::Passthrough, stages);
                    let now = Instant::now();
                    let mut assembler = ItemAssembler::new(
                        body.format,
                        body.transport,
                        AssemblyLimits::default(),
                        ItemSelection::TOOL_CALLS,
                    );
                    let mut rewriter = ResponseRewriter::new();
                    let mut released: Vec<ReleasedFrame> = Vec::new();
                    let mut frames: Vec<FrameRecord> = Vec::new();
                    let mut events = assembler.push(&body.input, now);
                    events.extend(assembler.finish(now));
                    let mut items = Vec::new();
                    for event in events {
                        match event {
                            AssemblyEvent::Frame(frame) => {
                                frames.push(frame.clone());
                                released.extend(rewriter.admit(frame));
                            }
                            AssemblyEvent::ItemCompleted(item) => items.push(item),
                            _ => {}
                        }
                    }
                    if items.is_empty() {
                        return Err(format!("{name}: no tool call").into());
                    }
                    for item in items {
                        open.store(false, Ordering::SeqCst);
                        let mut evaluation = Box::pin(pipeline.evaluate(item.clone()));
                        let mut cx = Context::from_waker(Waker::noop());
                        for _ in 0..3 {
                            if evaluation.as_mut().poll(&mut cx).is_ready() {
                                return Err(format!(
                                    "{name}: the gated stage did not hold the evaluation"
                                )
                                .into());
                            }
                        }
                        // Mid-chain: stage A's candidate exists privately.
                        let held_before = rewriter.held_frames();
                        let bytes: Vec<u8> =
                            released.iter().flat_map(|f| f.bytes.iter().copied()).collect();
                        if held_before == 0
                            || bytes.windows(7).any(|w| w == b"zqalpha")
                            || !body.input.starts_with(&bytes)
                            || released.iter().any(|f| {
                                frames.iter().any(|fr| {
                                    fr.id == f.id
                                        && fr.carries.iter().any(|c| c.item == item.item_ref)
                                })
                            })
                        {
                            return Err(
                                format!("{name}: an evaluating item leaked downstream").into()
                            );
                        }
                        if cancel {
                            drop(evaluation);
                            released.extend(rewriter.release_unmodified(item.item_ref));
                            continue;
                        }
                        open.store(true, Ordering::SeqCst);
                        let Poll::Ready(outcome) = evaluation.as_mut().poll(&mut cx) else {
                            return Err(
                                format!("{name}: evaluation did not finish once released").into()
                            );
                        };
                        if outcome.stages().len() != 3 || !Arc::ptr_eq(outcome.original(), &item) {
                            return Err(format!("{name}: outcome {:?}", outcome.stages()).into());
                        }
                        let (decision, more) = rewriter.settle(outcome);
                        if decision.kind != DecisionKind::EngineError
                            || decision.disposition != Disposition::Original
                        {
                            return Err(format!("{name}: {decision:?}").into());
                        }
                        released.extend(more);
                    }
                    if polls.load(Ordering::SeqCst) == 0 {
                        return Err(format!("{name}: the gated stage was never polled").into());
                    }
                    let output: Vec<u8> =
                        released.iter().flat_map(|f| f.bytes.iter().copied()).collect();
                    if output != body.input
                        || rewriter.held_frames() != 0
                        || released.iter().any(|f| f.rewritten)
                    {
                        return Err(format!(
                            "{name} (cancel {cancel}): output is not the provider bytes"
                        )
                        .into());
                    }
                    writeln!(
                        log,
                        "{name}: cancel={cancel}: nothing released mid-chain, original delivered"
                    )?;
                }
            }
            Ok(())
        },
    );
}

/// Stale-revision and wrong-digest proposals, and every other invalid
/// proposal, are rejected with a typed error and leave both the original
/// and the current candidate untouched.
#[test]
fn stale_or_mismatched_proposals_are_rejected_with_typed_errors() {
    run_logged(
        "stale_or_mismatched_proposals_are_rejected_with_typed_errors",
        |log| {
            let body = body_named("anthropic_messages_tools.sse");
            let run = drive(
                &body,
                &[],
                &pipeline(
                    PipelineMode::Correct,
                    FallbackPolicy::Passthrough,
                    Vec::new(),
                ),
                Settle::Immediately,
            );
            let items = run.completed();
            let write = items
                .iter()
                .find(|i| i.tool_call().is_some_and(|c| c.name == "Write"))
                .ok_or("no Write call")?
                .clone();
            let text = items.iter().find(|i| i.text().is_some()).ok_or("no text item")?.clone();
            let snapshot = (*write).clone();
            let declared = [rule("zqalpha")];
            let limits = AssemblyLimits::default();
            let mut tx = ItemTransaction::begin(write.clone(), digest_key(), limits);
            let original_digest = tx.original_digest();
            if tx.candidate().revision != CandidateRevision(0)
                || tx.candidate().digest != original_digest
                || tx.is_modified()
            {
                return Err("revision 0 is not the original".into());
            }
            let proposal = |revision, digest, replacement: Replacement| Proposal {
                rule: rule("zqalpha"),
                input_revision: revision,
                precondition_digest: digest,
                replacement,
            };
            let pretty = "{\n  \"file_path\": \"a.rs\",\n  \"content\": \"x  y\\n\"\n}";
            let applied = tx
                .apply(
                    StageOrdinal(0),
                    &declared,
                    proposal(
                        CandidateRevision(0),
                        original_digest,
                        Replacement::ToolArguments {
                            text: pretty.to_owned(),
                        },
                    ),
                )?
                .ok_or("a changed proposal created no revision")?;
            let r1 = tx.candidate().clone();
            // Anthropic carries `input` as a JSON value: the host stores it
            // without insignificant whitespace.
            let ItemBody::ToolCall(call) = &*r1.body else {
                return Err("candidate is not a tool call".into());
            };
            let ToolInput::Json(arguments) = &call.input else {
                return Err("candidate input is not JSON".into());
            };
            if arguments.text() != "{\"file_path\":\"a.rs\",\"content\":\"x  y\\n\"}"
                || arguments.carrier() != ArgumentCarrier::JsonValue
                || call.name != "Write"
                || applied.output_revision != CandidateRevision(1)
                || applied.input_revision != CandidateRevision(0)
                || applied.output_digest != r1.digest
                || applied.stage != StageOrdinal(0)
                || r1.digest == original_digest
                || r1.digest
                    != ItemDigest::compute(&digest_key(), write.format, &write.identity, &r1.body)
            {
                return Err(format!("unexpected revision 1: {r1:?} / {applied:?}").into());
            }
            let deep = format!("{{\"a\":{}1{}}}", "[".repeat(80), "]".repeat(80));
            let other_key = ItemDigest::compute(
                &DigestKey::new([1; 32]),
                write.format,
                &write.identity,
                &r1.body,
            );
            let arguments = |text: &str| Replacement::ToolArguments {
                text: text.to_owned(),
            };
            let cases: Vec<(&str, Proposal, ProposalRejection)> = vec![
                (
                    "stale revision",
                    proposal(CandidateRevision(0), original_digest, arguments("{}")),
                    ProposalRejection::StaleRevision {
                        current: CandidateRevision(1),
                        proposed: CandidateRevision(0),
                    },
                ),
                (
                    "future revision",
                    proposal(CandidateRevision(2), r1.digest, arguments("{}")),
                    ProposalRejection::StaleRevision {
                        current: CandidateRevision(1),
                        proposed: CandidateRevision(2),
                    },
                ),
                (
                    "original digest",
                    proposal(CandidateRevision(1), original_digest, arguments("{}")),
                    ProposalRejection::PreconditionDigestMismatch {
                        current: r1.digest,
                        proposed: original_digest,
                    },
                ),
                (
                    "digest under another key",
                    proposal(CandidateRevision(1), other_key, arguments("{}")),
                    ProposalRejection::PreconditionDigestMismatch {
                        current: r1.digest,
                        proposed: other_key,
                    },
                ),
                (
                    "text for a tool call",
                    proposal(
                        CandidateRevision(1),
                        r1.digest,
                        Replacement::Text {
                            text: "x".to_owned(),
                        },
                    ),
                    ProposalRejection::KindMismatch {
                        expected: "tool_arguments",
                        proposed: "text",
                    },
                ),
                (
                    "free-form for JSON input",
                    proposal(
                        CandidateRevision(1),
                        r1.digest,
                        Replacement::ToolFreeform {
                            text: "x".to_owned(),
                        },
                    ),
                    ProposalRejection::KindMismatch {
                        expected: "tool_arguments",
                        proposed: "tool_freeform",
                    },
                ),
                (
                    "JSON array",
                    proposal(CandidateRevision(1), r1.digest, arguments("[1]")),
                    ProposalRejection::InvalidArguments {
                        detail: "arguments are not a JSON object".to_owned(),
                    },
                ),
                (
                    "JSON string",
                    proposal(CandidateRevision(1), r1.digest, arguments("\"x\"")),
                    ProposalRejection::InvalidArguments {
                        detail: "arguments are not a JSON object".to_owned(),
                    },
                ),
            ];
            let mut checked = 0;
            for (label, proposal, expected) in cases {
                match tx.apply(StageOrdinal(1), &declared, proposal) {
                    Err(rejection) if rejection == expected => {}
                    other => {
                        return Err(format!("{label}: {other:?}, expected {expected:?}").into());
                    }
                }
                checked += 1;
            }
            let malformed = tx.apply(
                StageOrdinal(1),
                &declared,
                proposal(CandidateRevision(1), r1.digest, arguments("{\"a\":")),
            );
            if !matches!(malformed, Err(ProposalRejection::InvalidArguments { ref detail }) if detail.contains("EOF"))
            {
                return Err(format!("malformed arguments: {malformed:?}").into());
            }
            match tx.apply(
                StageOrdinal(1),
                &declared,
                proposal(CandidateRevision(1), r1.digest, arguments(&deep)),
            ) {
                Err(ProposalRejection::LimitExceeded(violation))
                    if violation.limit == LimitKind::JsonDepth && violation.maximum == 64 => {}
                other => return Err(format!("deep arguments: {other:?}").into()),
            }
            let undeclared = Proposal {
                rule: rule("other"),
                ..proposal(CandidateRevision(1), r1.digest, arguments("{}"))
            };
            match tx.apply(StageOrdinal(1), &declared, undeclared) {
                Err(ProposalRejection::UndeclaredRule { rule })
                    if rule == RuleRevision::new("other", "rev-1") => {}
                other => return Err(format!("undeclared rule: {other:?}").into()),
            }
            let other_revision = Proposal {
                rule: RuleRevision::new("zqalpha", "rev-2"),
                ..proposal(CandidateRevision(1), r1.digest, arguments("{}"))
            };
            if !matches!(
                tx.apply(StageOrdinal(1), &declared, other_revision),
                Err(ProposalRejection::UndeclaredRule { .. })
            ) {
                return Err("a different rule revision was accepted".into());
            }
            // An identical replacement is an idempotent no-op.
            let same = tx.apply(
                StageOrdinal(1),
                &declared,
                proposal(
                    CandidateRevision(1),
                    r1.digest,
                    arguments("{ \"file_path\" : \"a.rs\", \"content\": \"x  y\\n\" }"),
                ),
            )?;
            if same.is_some() {
                return Err(
                    "an identical (after canonicalization) replacement created a revision".into(),
                );
            }
            if *tx.candidate() != r1
                || tx.applied().len() != 1
                || **tx.original() != snapshot
                || !Arc::ptr_eq(tx.original(), &write)
                || tx.original_digest() != original_digest
            {
                return Err("a rejected proposal changed the transaction".into());
            }
            // Size limits on every replacement kind.
            let tight = AssemblyLimits {
                max_item_bytes: 8,
                ..AssemblyLimits::default()
            };
            let mut small = ItemTransaction::begin(write.clone(), digest_key(), tight);
            let digest = small.original_digest();
            match small.apply(
                StageOrdinal(0),
                &declared,
                proposal(CandidateRevision(0), digest, arguments("{\"a\":\"123\"}")),
            ) {
                Err(ProposalRejection::LimitExceeded(violation))
                    if violation.limit == LimitKind::ItemBytes
                        && violation.maximum == 8
                        && violation.observed == 11 => {}
                other => return Err(format!("oversized arguments: {other:?}").into()),
            }
            if small
                .apply(
                    StageOrdinal(0),
                    &declared,
                    proposal(CandidateRevision(0), digest, arguments("{\"a\":1}")),
                )?
                .is_none()
            {
                return Err("an 8-byte replacement under an 8-byte limit was refused".into());
            }
            let mut small_text = ItemTransaction::begin(text.clone(), digest_key(), tight);
            let digest = small_text.original_digest();
            match small_text.apply(
                StageOrdinal(0),
                &declared,
                proposal(
                    CandidateRevision(0),
                    digest,
                    Replacement::Text {
                        text: "123456789".to_owned(),
                    },
                ),
            ) {
                Err(ProposalRejection::LimitExceeded(violation)) if violation.observed == 9 => {}
                other => return Err(format!("oversized text: {other:?}").into()),
            }
            match small_text.apply(
                StageOrdinal(0),
                &declared,
                proposal(
                    CandidateRevision(0),
                    digest,
                    Replacement::ToolArguments {
                        text: "{}".to_owned(),
                    },
                ),
            ) {
                Err(ProposalRejection::KindMismatch {
                    expected: "text",
                    proposed: "tool_arguments",
                }) => {}
                other => return Err(format!("arguments for text: {other:?}").into()),
            }
            let applied = small_text.apply(
                StageOrdinal(0),
                &declared,
                proposal(
                    CandidateRevision(0),
                    digest,
                    Replacement::Text {
                        text: "12345678".to_owned(),
                    },
                ),
            )?;
            let ItemBody::Text(item) = &*small_text.candidate().body else {
                return Err("text candidate".into());
            };
            if applied.is_none()
                || item.text != "12345678"
                || Some(item.channel) != text.text().map(|t| t.channel)
            {
                return Err("text replacement".into());
            }
            // A free-form (Responses custom_tool_call) input.
            let responses = drive(
                &body_named("openai_responses_tools.sse"),
                &[],
                &pipeline(
                    PipelineMode::Correct,
                    FallbackPolicy::Passthrough,
                    Vec::new(),
                ),
                Settle::Immediately,
            );
            let patch = responses
                .completed()
                .into_iter()
                .find(|i| i.tool_call().is_some_and(|c| c.name == "apply_patch"))
                .ok_or("no apply_patch")?;
            let mut freeform = ItemTransaction::begin(patch.clone(), digest_key(), tight);
            let digest = freeform.original_digest();
            match freeform.apply(
                StageOrdinal(0),
                &declared,
                proposal(
                    CandidateRevision(0),
                    digest,
                    Replacement::ToolFreeform {
                        text: "123456789".to_owned(),
                    },
                ),
            ) {
                Err(ProposalRejection::LimitExceeded(violation)) if violation.observed == 9 => {}
                other => return Err(format!("oversized free-form input: {other:?}").into()),
            }
            match freeform.apply(
                StageOrdinal(0),
                &declared,
                proposal(
                    CandidateRevision(0),
                    digest,
                    Replacement::ToolArguments {
                        text: "{}".to_owned(),
                    },
                ),
            ) {
                Err(ProposalRejection::KindMismatch {
                    expected: "tool_freeform",
                    proposed: "tool_arguments",
                }) => {}
                other => return Err(format!("arguments for free-form input: {other:?}").into()),
            }
            freeform.apply(
                StageOrdinal(0),
                &declared,
                proposal(
                    CandidateRevision(0),
                    digest,
                    Replacement::ToolFreeform {
                        text: "patch".to_owned(),
                    },
                ),
            )?;
            if *freeform.candidate().body
                != ItemBody::ToolCall(ah_active_proxy::ToolCallItem {
                    name: "apply_patch".to_owned(),
                    input: ToolInput::Freeform {
                        text: "patch".to_owned(),
                    },
                })
            {
                return Err("free-form replacement".into());
            }
            // JSON-string carriers keep the exact proposed text.
            let chat = drive(
                &body_named("openai_chat_tools.json"),
                &[],
                &pipeline(
                    PipelineMode::Correct,
                    FallbackPolicy::Passthrough,
                    Vec::new(),
                ),
                Settle::Immediately,
            );
            let shell = chat
                .completed()
                .into_iter()
                .find(|i| i.tool_call().is_some())
                .ok_or("no chat call")?;
            let mut exact = ItemTransaction::begin(shell, digest_key(), limits);
            let digest = exact.original_digest();
            exact.apply(
                StageOrdinal(0),
                &declared,
                proposal(CandidateRevision(0), digest, arguments(pretty)),
            )?;
            let ItemBody::ToolCall(call) = &*exact.candidate().body else {
                return Err("chat candidate".into());
            };
            if !matches!(&call.input, ToolInput::Json(a) if a.text() == pretty && a.carrier() == ArgumentCarrier::JsonString)
            {
                return Err(
                    format!("JSON-string arguments were not kept exactly: {call:?}").into(),
                );
            }
            // Rejections are recorded per stage and roll the item back.
            let stale = pipeline(
                PipelineMode::Correct,
                FallbackPolicy::Passthrough,
                vec![
                    stage(
                        Corrector::new("zqalpha", tools_only()),
                        "zqalpha",
                        FallbackPolicy::Passthrough,
                    ),
                    stage(
                        Arc::new(Failing {
                            failure: Failure::Stale,
                            filter: tools_only(),
                        }),
                        "zqgamma",
                        FallbackPolicy::Passthrough,
                    ),
                ],
            );
            let outcome = block_on(stale.evaluate(write.clone()));
            let rejected = matches!(
                &outcome.stages()[1].result,
                StageResult::Rejected(ProposalRejection::StaleRevision {
                    current: CandidateRevision(1),
                    proposed: CandidateRevision(0)
                })
            );
            let (decision, _) = ResponseRewriter::new().settle(outcome);
            if !rejected
                || decision.kind != DecisionKind::EngineError
                || decision.disposition != Disposition::Original
                || decision.delivered_digest != Some(original_digest)
                || decision.correction.is_some()
                || *write != snapshot
            {
                return Err(format!("pipeline rejection: {decision:?}").into());
            }
            let message = ProposalRejection::StaleRevision {
                current: CandidateRevision(1),
                proposed: CandidateRevision(0),
            }
            .to_string();
            if message != "stale input revision r0; the current candidate is r1" {
                return Err(format!("rejection message {message:?}").into());
            }
            writeln!(
                log,
                "{checked} typed rejections plus limit, rule, kind and idempotence cases"
            )?;
            Ok(())
        },
    );
}

/// Each stage receives the original, the current candidate and its digest,
/// the pipeline revision, its ordinal, and the earlier applied rules; each
/// runs exactly once, and the final item composes every stage in order.
#[test]
fn pipeline_feeds_each_candidate_forward_and_runs_each_stage_once() {
    run_logged(
        "pipeline_feeds_each_candidate_forward_and_runs_each_stage_once",
        |log| {
            for name in [
                "openai_responses_tools.sse",
                "gemini_generate_content_tools.json",
                "openai_chat_tools.sse",
            ] {
                let body = body_named(name);
                let correctors = [
                    Corrector::new("zqalpha", tools_only()),
                    Corrector::new("zqbeta", tools_only()),
                    Corrector::new("zqgamma", tools_only()),
                ];
                let stages = correctors
                    .iter()
                    .map(|c| stage(c.clone(), c.tag, FallbackPolicy::Passthrough))
                    .collect();
                let pipeline = pipeline(PipelineMode::Correct, FallbackPolicy::Passthrough, stages);
                let run = drive(&body, &[], &pipeline, Settle::Immediately);
                let items = run.completed();
                for corrector in &correctors {
                    if corrector.seen.lock().expect("request log").len() != items.len() {
                        return Err(format!(
                            "{name}: {} did not run exactly once per item",
                            corrector.tag
                        )
                        .into());
                    }
                }
                for item in items.iter().filter(|item| item.tool_call().is_some()) {
                    let decision = run.decision(item.item_ref);
                    let correction =
                        decision.correction.as_ref().ok_or("tool call not corrected")?;
                    let mut expected_digest = decision.original_digest;
                    for (ordinal, corrector) in correctors.iter().enumerate() {
                        let seen = corrector.seen.lock().expect("request log");
                        let request = seen
                            .iter()
                            .find(|r| r.original.item_ref == item.item_ref)
                            .ok_or("item not evaluated")?;
                        if &*request.pipeline_revision != "pipeline-test-rev"
                            || request.stage != StageOrdinal(ordinal as u32)
                            || !Arc::ptr_eq(&request.original, item)
                            || request.original_digest != decision.original_digest
                            || request.candidate.revision != CandidateRevision(ordinal as u32)
                            || request.candidate.digest != expected_digest
                            || request.applied.len() != ordinal
                            || request.applied.iter().enumerate().any(|(i, a)| {
                                a.rule.rule_id != correctors[i].tag
                                    || a.stage != StageOrdinal(i as u32)
                            })
                        {
                            return Err(
                                format!("{name}: stage {ordinal} request {request:?}").into()
                            );
                        }
                        let StageResult::Applied(applied) = &decision.stages[ordinal].result else {
                            return Err(format!("{name}: stage {ordinal} not applied").into());
                        };
                        expected_digest = applied.output_digest;
                    }
                    let content = content_of(correction.corrected()).0;
                    // JSON arguments gain each member in front; free-form input
                    // gains each line at the end.
                    let mut tags = ["zqgamma", "zqbeta", "zqalpha"];
                    if matches!(&correction.corrected().body, ItemBody::ToolCall(c) if matches!(c.input, ToolInput::Freeform { .. }))
                    {
                        tags.reverse();
                    }
                    let positions: Vec<Option<usize>> =
                        tags.iter().map(|tag| content.find(tag)).collect();
                    if positions.iter().any(Option::is_none)
                        || !positions.windows(2).all(|w| w[0] < w[1])
                        || correction.applied().len() != 3
                        || correction.revision() != CandidateRevision(3)
                    {
                        return Err(format!("{name}: composed content {content}").into());
                    }
                    if decision.delivered_digest != Some(expected_digest)
                        || &*decision.pipeline_revision != "pipeline-test-rev"
                        || decision.identity != item.identity
                    {
                        return Err(format!("{name}: decision {decision:?}").into());
                    }
                }
                assert_reparses_to_decisions(&body, &run)?;
                writeln!(
                    log,
                    "{name}: three ordered stages composed for every tool call"
                )?;
            }
            Ok(())
        },
    );
}

/// The session mode and the failure policies map stage results onto the
/// decision vocabulary and onto what is delivered.
#[test]
fn modes_and_policies_decide_delivery() {
    run_logged("modes_and_policies_decide_delivery", |log| {
        let body = body_named("openai_responses_tools.sse");
        let correct_then = |failure: Failure, mode: PipelineMode, policy: FallbackPolicy| {
            pipeline(
                mode,
                FallbackPolicy::Passthrough,
                vec![
                    stage(
                        Corrector::new("zqalpha", tools_only()),
                        "zqalpha",
                        FallbackPolicy::Passthrough,
                    ),
                    stage(
                        Arc::new(Failing {
                            failure,
                            filter: tools_only(),
                        }),
                        "zqgamma",
                        policy,
                    ),
                ],
            )
        };
        use DecisionKind as K;
        use Disposition as D;
        use FallbackPolicy::{Block, Passthrough};
        use PipelineMode::{Correct, Enforce, Observe};
        let cases: Vec<(&str, DecisionPipeline, K, D)> = vec![
            (
                "observe proposal",
                pipeline(
                    Observe,
                    Block,
                    vec![stage(
                        Corrector::new("zqalpha", tools_only()),
                        "zqalpha",
                        Block,
                    )],
                ),
                K::WouldCorrect,
                D::Original,
            ),
            (
                "enforce correction",
                pipeline(
                    Enforce,
                    Block,
                    vec![stage(
                        Corrector::new("zqalpha", tools_only()),
                        "zqalpha",
                        Block,
                    )],
                ),
                K::Corrected,
                D::Corrected,
            ),
            (
                "correct ambiguous",
                correct_then(Failure::Ambiguous, Correct, Block),
                K::Ambiguous,
                D::Original,
            ),
            (
                "enforce ambiguous",
                correct_then(Failure::Ambiguous, Enforce, Passthrough),
                K::Ambiguous,
                D::Blocked,
            ),
            (
                "observe ambiguous",
                correct_then(Failure::Ambiguous, Observe, Block),
                K::Ambiguous,
                D::Original,
            ),
            (
                "correct unrepairable",
                correct_then(Failure::InvalidUnrepairable, Correct, Block),
                K::InvalidUnrepairable,
                D::Original,
            ),
            (
                "enforce unrepairable",
                correct_then(Failure::InvalidUnrepairable, Enforce, Passthrough),
                K::InvalidUnrepairable,
                D::Blocked,
            ),
            (
                "correct block",
                correct_then(Failure::Block, Correct, Passthrough),
                K::Blocked,
                D::Blocked,
            ),
            (
                "observe block",
                correct_then(Failure::Block, Observe, Block),
                K::Blocked,
                D::Original,
            ),
            (
                "correct error, pass-through",
                correct_then(Failure::PluginError, Correct, Passthrough),
                K::EngineError,
                D::Original,
            ),
            (
                "enforce error, pass-through",
                correct_then(Failure::PluginError, Enforce, Passthrough),
                K::EngineError,
                D::Original,
            ),
            (
                "correct error, block",
                correct_then(Failure::PluginError, Correct, Block),
                K::EngineError,
                D::Blocked,
            ),
            (
                "observe error, block",
                correct_then(Failure::PluginError, Observe, Block),
                K::EngineError,
                D::Original,
            ),
            (
                "observe rejection, block",
                correct_then(Failure::Stale, Observe, Block),
                K::EngineError,
                D::Original,
            ),
        ];
        for (label, pipeline, kind, disposition) in cases {
            let run = drive(&body, &[], &pipeline, Settle::Immediately);
            let tools: Vec<Arc<LogicalItem>> =
                run.completed().into_iter().filter(|i| i.tool_call().is_some()).collect();
            if tools.len() != 3 {
                return Err(format!("{label}: {} tool calls", tools.len()).into());
            }
            for item in &tools {
                let decision = run.decision(item.item_ref);
                let delivered = match disposition {
                    D::Original => Some(decision.original_digest),
                    D::Blocked | D::Discarded => None,
                    D::Corrected => decision.correction.as_ref().map(|c| c.corrected_digest()),
                };
                if decision.kind != kind
                    || decision.disposition != disposition
                    || decision.delivered_digest != delivered
                    || delivered.is_none() && disposition != D::Blocked
                {
                    return Err(format!("{label}: {decision:#?}").into());
                }
                if disposition != D::Corrected && decision.correction.is_some() {
                    return Err(format!("{label}: a correction was committed").into());
                }
                if !matches!(decision.stages[0].result, StageResult::Applied(_)) {
                    return Err(format!("{label}: the proposal was not recorded").into());
                }
            }
            match disposition {
                D::Original => assert_lossless_fast_path(label, &run, &body.input)?,
                D::Corrected => assert_reparses_to_decisions(&body, &run)?,
                D::Blocked | D::Discarded => {
                    let first_tool_frame = run
                        .frames
                        .iter()
                        .find(|f| f.carries.iter().any(|c| c.item == tools[0].item_ref))
                        .ok_or("no tool frame")?
                        .id;
                    if run.held == 0
                        || run.released.iter().any(|f| f.id >= first_tool_frame || f.rewritten)
                    {
                        return Err(format!("{label}: blocked frames were released").into());
                    }
                }
            }
            writeln!(log, "{label}: {kind:?} / {disposition:?}")?;
        }
        Ok(())
    });
}

/// The host's final check rolls back a candidate whose provider
/// representations conflicted or cannot carry it, under the pipeline's
/// failure policy.
#[test]
fn final_host_check_rolls_back_conflicting_or_unencodable_items() {
    run_logged(
        "final_host_check_rolls_back_conflicting_or_unencodable_items",
        |log| {
            // A response.completed copy that contradicts the streamed call.
            let mut conflicting = body_named("openai_responses_tools.sse");
            let text = String::from_utf8(conflicting.input.clone())?;
            let completed_at = text
                .find("data: {\"type\":\"response.completed\"")
                .ok_or("no response.completed")?;
            let (head, tail) = text.split_at(completed_at);
            conflicting.input =
                format!("{head}{}", tail.replacen("head -20", "head -21", 1)).into_bytes();
            conflicting.name = "responses with a conflicting response.completed".to_owned();
            // A Gemini call without `args`, and an Anthropic call that streamed
            // no input_json_delta: no representation can carry new arguments.
            let gemini = custom_body(
                "gemini call without args",
                WireFormat::GeminiGenerateContent,
                Transport::Sse,
                "data: {\"candidates\": [{\"content\": {\"parts\": [{\"functionCall\": {\"name\": \"list_directory\"}}],\"role\": \"model\"},\"finishReason\": \"STOP\",\"index\": 0}],\"responseId\": \"r_1\"}\r\n\r\n",
            );
            let anthropic = custom_body(
                "anthropic call without deltas",
                WireFormat::AnthropicMessages,
                Transport::Sse,
                concat!(
                    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n",
                    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"Bash\",\"input\":{}}}\n\n",
                    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":5}}\n\n",
                    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                ),
            );
            let gemini_frame = FrameId(0);
            let cases: Vec<(Body, Option<HostFailure>)> = vec![
                (conflicting, Some(HostFailure::RepresentationConflict)),
                (
                    gemini,
                    Some(HostFailure::Unencodable(EncodeError::MissingCarrier {
                        frame: gemini_frame,
                        pointer: "/candidates/0/content/parts/0/functionCall/args".to_owned(),
                    })),
                ),
                (
                    anthropic,
                    Some(HostFailure::Unencodable(EncodeError::NoContentCarrier)),
                ),
            ];
            for (body, failure) in cases {
                for policy in [FallbackPolicy::Passthrough, FallbackPolicy::Block] {
                    let pipeline = pipeline(
                        PipelineMode::Correct,
                        policy,
                        vec![stage(
                            Corrector::new("zqalpha", tools_only()),
                            "zqalpha",
                            FallbackPolicy::Passthrough,
                        )],
                    );
                    let run = drive(&body, &[], &pipeline, Settle::AtEnd);
                    let failed: Vec<&ItemDecision> =
                        run.decisions.iter().filter(|d| d.host_failure.is_some()).collect();
                    let [decision] = failed[..] else {
                        return Err(format!("{}: host failures {failed:?}", body.name).into());
                    };
                    let blocked = policy == FallbackPolicy::Block;
                    if decision.host_failure != failure
                        || decision.kind != DecisionKind::EngineError
                        || decision.correction.is_some()
                        || decision.disposition
                            != if blocked {
                                Disposition::Blocked
                            } else {
                                Disposition::Original
                            }
                        || decision.delivered_digest
                            != if blocked {
                                None
                            } else {
                                Some(decision.original_digest)
                            }
                        || !matches!(decision.stages[0].result, StageResult::Applied(_))
                    {
                        return Err(format!("{}: {decision:#?}", body.name).into());
                    }
                    let output = run.output();
                    if output.windows(7).any(|w| w == b"zqalpha")
                        && run.decisions.iter().all(|d| d.correction.is_none())
                    {
                        return Err(format!(
                            "{}: an uncommitted candidate was released",
                            body.name
                        )
                        .into());
                    }
                    if blocked {
                        if run.held == 0
                            || run.released.iter().any(|r| {
                                run.raw(r.id).carries.iter().any(|c| c.item == decision.item)
                            })
                        {
                            return Err(format!("{}: blocked item released", body.name).into());
                        }
                    } else if run.decisions.len() == 1 {
                        assert_lossless_fast_path(&body.name, &run, &body.input)?;
                    } else {
                        // The other calls still commit; the conflicting one
                        // keeps its provider bytes everywhere.
                        for released in &run.released {
                            let frame = run.raw(released.id);
                            if frame.carries.iter().any(|c| {
                                c.item == decision.item && c.role != RepresentationRole::Echo
                            }) && released.rewritten
                                && !frame.carries.iter().any(|c| c.item != decision.item)
                            {
                                return Err(format!(
                                    "{}: {} of the rolled-back item was rewritten",
                                    body.name, frame.id
                                )
                                .into());
                            }
                        }
                        if run
                            .decisions
                            .iter()
                            .filter(|d| d.kind == DecisionKind::Corrected)
                            .count()
                            != 2
                        {
                            return Err(format!(
                                "{}: the other calls were not corrected",
                                body.name
                            )
                            .into());
                        }
                    }
                    writeln!(
                        log,
                        "{} ({policy:?}): {:?}",
                        body.name, decision.host_failure
                    )?;
                }
            }
            let message = EncodeError::MissingCarrier {
                frame: FrameId(3),
                pointer: "/a".to_owned(),
            }
            .to_string();
            if message != "frame#3 has no value at /a to carry the corrected content" {
                return Err(format!("encode error message {message:?}").into());
            }
            Ok(())
        },
    );
}

/// Parallel calls whose fragments share frames are corrected independently:
/// a frame carrying both calls is rewritten for each, and correcting only
/// one leaves the other's bytes in the shared frames intact.
#[test]
fn parallel_corrections_share_frames_without_mixing() {
    run_logged("parallel_corrections_share_frames_without_mixing", |log| {
        for name in [
            "openai_chat_interleaved.sse",
            "openai_responses_interleaved.sse",
        ] {
            let body = body_named(name);
            let both = drive(&body, &[], &correcting(tools_only()), Settle::Immediately);
            let tools: Vec<Arc<LogicalItem>> =
                both.completed().into_iter().filter(|i| i.tool_call().is_some()).collect();
            if tools.len() != 2 {
                return Err(format!("{name}: {} tool calls", tools.len()).into());
            }
            let shared =
                both.frames
                    .iter()
                    .filter(|frame| {
                        tools.iter().all(|tool| {
                            frame.carries.iter().any(|c| {
                                c.item == tool.item_ref && c.role == RepresentationRole::Delta
                            })
                        })
                    })
                    .count();
            if name.contains("chat") && shared == 0 {
                return Err(format!("{name}: no frame carries fragments of both calls").into());
            }
            assert_every_representation_rewritten(name, &both)?;
            assert_reparses_to_decisions(&body, &both)?;
            let first = tools[0].item_ref;
            let one = drive(
                &body,
                &[],
                &correcting(Arc::new(move |item: &LogicalItem| item.item_ref == first)),
                Settle::Immediately,
            );
            assert_every_representation_rewritten(name, &one)?;
            assert_reparses_to_decisions(&body, &one)?;
            let again = completed(&reparse(&body, &one.output()));
            let untouched = again
                .iter()
                .find(|i| i.item_ref == tools[1].item_ref)
                .ok_or("second call lost")?;
            if untouched.body != tools[1].body
                || one.decision(tools[1].item_ref).kind != DecisionKind::Unchanged
            {
                return Err(format!("{name}: the uncorrected call changed").into());
            }
            writeln!(
                log,
                "{name}: {shared} shared frames; both and one-of-two corrections re-parse exactly"
            )?;
        }
        Ok(())
    });
}
