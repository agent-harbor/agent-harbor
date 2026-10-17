// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **Active Proxy response note** — the `proxy-inject` delivery tier of
//! `specs/Agent-Notification-Channel.md` § "Active Proxy delivery
//! (`proxy-inject`)" (milestone M5).
//!
//! An agent that has no native way to be told about an Agent Harbor event —
//! no verified hook contract, no verified background stream-watching tool —
//! still sends every request through the proxy. So the proxy appends an Agent
//! Harbor **system note** carrying the session's queued events to the next
//! upstream response, and the agent receives it as part of what the model
//! said. The pieces:
//!
//! - **Who is noted.** Only a session the launcher handed a
//!   [`ProxyNoteSpec`] — `proxy-inject`, or `native-stream` as the fallback
//!   until its monitor attaches; never `native-hook` — and only while the
//!   session's own `ah agent monitor` is not attached: the claim is refused
//!   inside its write transaction while the monitor's presence is fresh
//!   ([`AgentEventQueue::claim_unless_monitor_attached`]), the batch starts
//!   after what the monitor wrote out, and the monitor starts after what the
//!   note delivered, so no event reaches the agent twice.
//! - **Which responses.** Inference responses of a request that is not in a
//!   constrained output mode ([`wire::suppression`]): structured output,
//!   forced tool use or a prefill would change meaning with an extra item.
//! - **Where in the response.** At the structured-item boundary
//!   [`response::ResponseNoter`] finds — after everything the model produced,
//!   never inside a streamed item and never in place of a tool call — in the
//!   response's own wire format, so the agent's parser accepts it.
//! - **Which events, at most once.** The proxy reads its reader's next batch
//!   without consuming it ([`AgentEventQueue::peek_for_reader`]) and claims it
//!   with a compare-and-set of its persisted cursor
//!   ([`AgentEventQueue::advance_reader_cursor`]) only once it holds a
//!   boundary to put it at. Events it has no boundary for — the queue was
//!   empty, the response was suppressed or cut short — are never claimed and
//!   stay queued for a later response. A proxy that runs inside the agent's
//!   sandbox, where the daemon database is read-only, claims through the
//!   `proxy-inject` drain endpoint its launcher bound outside
//!   ([`ProxyNoteSpec::endpoint`]) instead.
//! - **Audit.** Each note is recorded before delivery in the synthesized-turn
//!   ledger (`specs/Active-Proxy.md` § "Injected notes") as an
//!   `origin: agent_harbor_injected` record carrying its notification ids, the
//!   exact inserted bytes, and where in the provider's unmodified bytes they
//!   were inserted. A note the ledger cannot record is not delivered, and its
//!   claim is undone. The provider's bytes themselves pass to the agent
//!   unchanged around the insertion, and the trusted capture keeps them as the
//!   provider sent them.
//! - **What the provider sees.** When the agent replays its history, the note
//!   is folded out of the model's turn into the following one
//!   ([`wire::fold_injected_notes`]), so the model is never shown Agent Harbor
//!   text as its own output and the provider is never sent a turn it did not
//!   produce.

mod json_span;
pub mod response;
pub mod wire;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use ah_domain_types::notification_notice::AgentNotice;
use ah_domain_types::proxy_note::{
    MAX_EVENTS_PER_NOTE, NOTE_ID_PREFIX, PROXY_INJECT_READER, ProxyNoteSpec, folded_note_text,
    render_proxy_note,
};
use ah_notification_routing::drain_endpoint::{
    ClaimAnswer, DrainClientError, DrainOp, DrainRequest, DrainResponse, exchange, notice_of,
};
use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, AgentSessionRecords, BatchClaim, ClaimOutcome,
    MONITOR_DELIVERED_READER, NotificationStore, SqliteAgentSessionRecords,
};
use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::monitor_bootstrap::{LEDGER_SCHEMA, MonitorBootstrap, SynthesizedTurnLedger};

pub use response::{Boundary, Piece, ResponseNoter};
pub use wire::{
    FoldedNote, NoteEndpoint, NoteWire, fold_injected_notes, fold_injected_notes_where,
    may_carry_note, note_endpoint, suppression,
};

/// The ledger record kind of a delivered note.
pub const LEDGER_KIND_NOTE: &str = "notification_note";

/// The ledger record kind of the first fold of a note out of the model's turn
/// in a request sent upstream (the next-request convergence outcome).
pub const LEDGER_KIND_NOTE_FOLDED: &str = "notification_note_folded";

/// The `origin` of every note record: Agent Harbor wrote the note into a
/// provider response. Distinct from a synthesized turn's
/// `agent_harbor_synthesized`, which replaced the provider entirely.
pub const LEDGER_ORIGIN_INJECTED: &str = "agent_harbor_injected";

const OPERATION: &str = "proxy_note";

/// The session's queue, opened once the first boundary needs it.
struct SessionQueue {
    queue: AgentEventQueue,
    /// The organization and session as the session record spells them.
    org_id: String,
    session_id: String,
}

impl std::fmt::Debug for SessionQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionQueue")
            .field("org_id", &self.org_id)
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

/// One session's response notes: the spec the launcher resolved, the ledger,
/// and the session's queue.
#[derive(Debug)]
pub struct NoteInjector {
    spec: ProxyNoteSpec,
    org_id: String,
    ledger: SynthesizedTurnLedger,
    queue: tokio::sync::Mutex<Option<Arc<SessionQueue>>>,
    /// Serializes claims within this proxy. The compare-and-set already makes
    /// a claim at most once across processes; this keeps two concurrent
    /// responses of one session from peeking the same batch only for one of
    /// them to lose.
    claim: tokio::sync::Mutex<()>,
    recorded_folds: Mutex<HashSet<String>>,
    /// Notes delivered with Responses responses, by provider response id
    /// ([`Self::carry_into`]).
    carried: Mutex<std::collections::HashMap<String, CarriedNote>>,
    /// Every note this session was delivered — note id to the SHA-256 of its
    /// text — the only notes the fold takes out of the model's turn
    /// ([`Self::is_delivered_note`]).
    delivered: Mutex<std::collections::HashMap<String, String>>,
    /// Whether the notes a previous run of the proxy recorded in the ledger
    /// were read into [`Self::carried`] and [`Self::delivered`] (once, on
    /// first need; this process records its own as it delivers them).
    ledger_loaded: std::sync::Once,
    /// The session's monitor bootstrap in this proxy, if it has one
    /// ([`Self::defer_to_bootstrap`]).
    bootstrap: std::sync::OnceLock<Arc<MonitorBootstrap>>,
}

/// The `route` a note record names: how its events were claimed.
const ROUTE_DATABASE: &str = "database";
const ROUTE_ENDPOINT: &str = "endpoint";

/// Where a note's events are claimed.
enum Route {
    /// The daemon database, directly.
    Database(Arc<SessionQueue>),
    /// A `proxy-inject` drain endpoint outside the agent's sandbox.
    Endpoint(std::path::PathBuf),
}

impl Route {
    /// The `route` a note record names.
    fn name(&self) -> &'static str {
        match self {
            Self::Database(_) => ROUTE_DATABASE,
            Self::Endpoint(_) => ROUTE_ENDPOINT,
        }
    }
}

/// Why a route could not be read.
enum RouteError {
    /// Nothing listens at the endpoint; nothing was read.
    Unreachable,
    /// Anything else; logged.
    Failed,
}

/// A batch read but not consumed.
struct Batch {
    cursor: u64,
    /// Where the batch starts (after what this reader and the session's own
    /// monitor delivered).
    start: u64,
    notices: Vec<AgentNotice>,
    remaining: usize,
}

/// What a claim came to.
enum Claim {
    Claimed,
    /// Nothing was claimed (lost, monitor attached, refused, failed write).
    NotClaimed,
    /// The endpoint did not answer: the claim may or may not have been
    /// granted.
    Unknown,
}

/// A note rendered for one boundary, before it is recorded.
struct PreparedNote {
    note_id: String,
    notices: Vec<AgentNotice>,
    remaining: usize,
    /// The note's text, before the wire's encoding.
    note: String,
    delivered: Vec<u8>,
}

/// How a note's bytes are produced at a boundary: [`Boundary::render`] for a
/// byte stream, or the WebSocket messages joined by line breaks.
type Render<'a> = &'a (dyn Fn(&Boundary, &str, &str) -> Vec<u8> + Sync);

impl PreparedNote {
    /// The note for `notices` at `boundary`, `None` when there are none.
    fn new(
        notices: Vec<AgentNotice>,
        remaining: usize,
        boundary: &Boundary,
        render: Render<'_>,
    ) -> Option<Self> {
        let note_id = format!("{NOTE_ID_PREFIX}{}", uuid::Uuid::new_v4().simple());
        let note = render_proxy_note(&note_id, &notices, remaining)?;
        let delivered = render(boundary, &note_id, &note);
        Some(Self {
            note_id,
            notices,
            remaining,
            note,
            delivered,
        })
    }
}

/// A note delivered with an OpenAI Responses response, to carry into the
/// request that continues that response by `previous_response_id`.
#[derive(Debug, Clone)]
struct CarriedNote {
    note_id: String,
    note: String,
}

impl NoteInjector {
    /// Notes for `spec`, in the organization it names. Refuses a spec that
    /// does not validate or names no ledger, and fails if the ledger cannot be
    /// opened: a note that cannot be audited is not injected.
    pub fn new(spec: ProxyNoteSpec) -> Result<Self> {
        spec.validate().context("invalid proxy note spec")?;
        let Some(ledger_path) = spec.ledger.clone() else {
            bail!("the proxy note spec names no audit ledger, so no note may be injected");
        };
        let ledger = SynthesizedTurnLedger::open(&ledger_path)?;
        Ok(Self {
            org_id: spec.org_id.clone(),
            spec,
            ledger,
            queue: tokio::sync::Mutex::new(None),
            claim: tokio::sync::Mutex::new(()),
            recorded_folds: Mutex::new(HashSet::new()),
            carried: Mutex::new(std::collections::HashMap::new()),
            delivered: Mutex::new(std::collections::HashMap::new()),
            ledger_loaded: std::sync::Once::new(),
            bootstrap: std::sync::OnceLock::new(),
        })
    }

    /// Defer to the session's monitor bootstrap in this proxy: once it has
    /// started `ah agent monitor`, no batch is claimed until a monitor of the
    /// session has recorded a delivery. A monitor in a sandbox that denies it
    /// the database write streams every event without being able to record
    /// that it is attached, and the note must not deliver the same events
    /// beside it (`BatchClaim::after_monitor_bootstrap`). Set once; a second
    /// call is ignored.
    pub fn defer_to_bootstrap(&self, bootstrap: Arc<MonitorBootstrap>) {
        let _ = self.bootstrap.set(bootstrap);
    }

    /// Whether this proxy's monitor bootstrap has started a monitor.
    fn monitor_bootstrapped(&self) -> bool {
        self.bootstrap.get().is_some_and(|bootstrap| bootstrap.bootstrapped())
    }

    /// The spec.
    pub fn spec(&self) -> &ProxyNoteSpec {
        &self.spec
    }

    /// The audit ledger.
    pub fn ledger(&self) -> &SynthesizedTurnLedger {
        &self.ledger
    }

    /// Whether the response to this request may carry a note: an inference
    /// request that is not suppressed. Logs why not at `debug`.
    pub fn arm(&self, endpoint: NoteEndpoint, payload: &Value) -> Option<NoteWire> {
        let NoteEndpoint::Inference(wire) = endpoint else {
            return None;
        };
        if let Some(reason) = suppression(wire, payload) {
            tracing::debug!(
                component = "llm-api-proxy",
                operation = OPERATION,
                session_id = %self.spec.session_id,
                wire = wire.as_str(),
                reason = %reason,
                "no note on this response; queued events wait for a later one"
            );
            return None;
        }
        Some(wire)
    }

    /// The session's queue, opened and resolved on first use. `None` — and a
    /// later boundary retries — while the database or the session record does
    /// not exist yet.
    async fn session_queue(&self) -> Option<Arc<SessionQueue>> {
        let mut slot = self.queue.lock().await;
        if let Some(queue) = slot.as_ref() {
            return Some(queue.clone());
        }
        match self.open_session_queue().await {
            Ok(Some(queue)) => {
                let queue = Arc::new(queue);
                *slot = Some(queue.clone());
                Some(queue)
            }
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(
                    component = "llm-api-proxy",
                    operation = OPERATION,
                    session_id = %self.spec.session_id,
                    database = %self.spec.database.display(),
                    "cannot open the session's notification queue; no note this time: {error:#}"
                );
                None
            }
        }
    }

    async fn open_session_queue(&self) -> Result<Option<SessionQueue>> {
        let database = &self.spec.database;
        if !database.exists() {
            tracing::debug!(
                component = "llm-api-proxy",
                operation = OPERATION,
                session_id = %self.spec.session_id,
                database = %database.display(),
                "the daemon database does not exist yet; no note this time"
            );
            return Ok(None);
        }
        // The proxy writes its reader cursor, so the store is opened (and
        // migrated idempotently) the way the hook's drain opens it.
        let store = NotificationStore::open_at_url(&format!("sqlite:{}", database.display()))
            .await
            .with_context(|| format!("open the notification store at {}", database.display()))?;
        let records = SqliteAgentSessionRecords::new(store.pool().clone());
        let Some(target) = records
            .resolve_within_org(&self.org_id, &self.spec.session_id)
            .await
            .context("resolve the session record")?
        else {
            tracing::debug!(
                component = "llm-api-proxy",
                operation = OPERATION,
                session_id = %self.spec.session_id,
                "no session of that id in this organization; no note this time"
            );
            return Ok(None);
        };
        Ok(Some(SessionQueue {
            // A reader appends nothing; an empty allowlist makes that
            // structural.
            queue: AgentEventQueue::new(store.pool().clone(), AdmissionAllowlist::new()),
            org_id: target.org_id,
            session_id: target.session_id,
        }))
    }

    /// The bytes to put at `boundary` — a note carrying the session's next
    /// batch of events, claimed and recorded — or `None` when nothing is to be
    /// delivered there. In every `None` case no event is consumed.
    ///
    /// Both routes run the same two phases. The batch is read without being
    /// consumed — after what this reader and the session's own monitor have
    /// already delivered into the agent — and the note is rendered. Then the
    /// batch is claimed by compare-and-set, refused while the session's own
    /// monitor is attached, and the note is recorded. A note the ledger cannot
    /// record is not delivered, and its claim is given back. A proxy handed a
    /// drain endpoint (it runs in the agent's sandbox, where the database is
    /// read-only) runs the phases through the endpoint and falls back to the
    /// database only when the endpoint is unreachable, as the hook does.
    pub async fn note_at(
        &self,
        boundary: &Boundary,
        wire: NoteWire,
        streaming: bool,
    ) -> Option<Vec<u8>> {
        self.note_with(boundary, wire, streaming, &|boundary, id, note| {
            boundary.render(id, note)
        })
        .await
    }

    /// [`Self::note_at`] for an OpenAI Responses stream carried over a
    /// WebSocket: the note's events, one per message.
    pub async fn websocket_note_at(&self, boundary: &Boundary) -> Option<Vec<String>> {
        let render = |boundary: &Boundary, id: &str, note: &str| {
            boundary
                .render_websocket_events(id, note)
                .unwrap_or_default()
                .join("\n")
                .into_bytes()
        };
        let delivered = self.note_with(boundary, NoteWire::OpenAiResponses, true, &render).await?;
        Some(String::from_utf8_lossy(&delivered).lines().map(str::to_string).collect())
    }

    async fn note_with(
        &self,
        boundary: &Boundary,
        wire: NoteWire,
        streaming: bool,
        render: Render<'_>,
    ) -> Option<Vec<u8>> {
        let _claim = self.claim.lock().await;
        let mut route = match self.spec.endpoint.clone() {
            Some(endpoint) => Route::Endpoint(endpoint),
            None => Route::Database(self.session_queue().await?),
        };
        let batch = match self.peek(&route).await {
            Ok(batch) => batch,
            Err(RouteError::Unreachable) => {
                route = Route::Database(self.session_queue().await?);
                self.peek(&route).await.ok()?
            }
            Err(RouteError::Failed) => return None,
        }?;
        let last = batch.notices.last()?.id;
        let cursor = batch.cursor;
        let claim = BatchClaim {
            expected: cursor,
            start: batch.start,
            to: last,
            after_monitor_bootstrap: self.monitor_bootstrapped(),
        };
        let prepared = PreparedNote::new(batch.notices, batch.remaining, boundary, render)?;
        match self.claim_batch(&route, claim).await {
            Claim::Claimed => {}
            Claim::NotClaimed => return None,
            Claim::Unknown => {
                // The claim may have been granted before its answer was lost:
                // give it back, which undoes nothing if it was not.
                self.release(&route, last, cursor).await;
                return None;
            }
        }
        if let Err(error) = self.record_note(&prepared, boundary, wire, streaming, route.name()) {
            let released = self.release(&route, last, cursor).await;
            tracing::error!(
                component = "llm-api-proxy",
                operation = OPERATION,
                session_id = %self.spec.session_id,
                claim_released = released,
                "not delivering the note: it could not be recorded in the audit ledger: {error:#}"
            );
            return None;
        }
        self.log_delivery(&prepared, wire, streaming, route.name());
        self.load_ledger();
        if let Ok(mut delivered) = self.delivered.lock() {
            delivered.insert(prepared.note_id.clone(), note_digest(&prepared.note));
        }
        if let (NoteWire::OpenAiResponses, Some(response_id)) =
            (wire, boundary.provider_response_id.clone())
        {
            if let Ok(mut carried) = self.carried.lock() {
                carried.insert(
                    response_id,
                    CarriedNote {
                        note_id: prepared.note_id.clone(),
                        note: prepared.note.clone(),
                    },
                );
            }
        }
        Some(prepared.delivered)
    }

    /// Carry the note delivered with the response a Responses request
    /// continues (`previous_response_id`) into that request, as a user
    /// message at the end of its input — unless the request already replays
    /// that note and the fold placed it (`already`). Returns the notes
    /// carried.
    ///
    /// The provider builds a continued conversation from the output **it**
    /// stored, which never held the note, and the client sends only what is
    /// new — so without this the model would never see the note. Every
    /// request continuing a noted response gets it (a retried request too),
    /// and the provider then stores it with that turn. A note delivered
    /// before a proxy restart is found again in the ledger.
    fn carry_into(&self, payload: &mut Value, already: &[FoldedNote]) -> Vec<FoldedNote> {
        let Some(previous) =
            payload.get("previous_response_id").and_then(Value::as_str).map(str::to_string)
        else {
            return Vec::new();
        };
        self.load_ledger();
        let remembered =
            self.carried.lock().ok().and_then(|carried| carried.get(&previous).cloned());
        let Some(carried) = remembered else {
            return Vec::new();
        };
        if already.iter().any(|folded| folded.note_id == carried.note_id) {
            return Vec::new();
        }
        let message = json!({"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": folded_note_text(&carried.note)}]});
        match payload.get_mut("input") {
            Some(Value::Array(items)) => items.push(message),
            Some(Value::String(text)) => {
                let original = json!({"type": "message", "role": "user",
                    "content": [{"type": "input_text", "text": text.clone()}]});
                payload["input"] = json!([original, message]);
            }
            _ => payload["input"] = json!([message]),
        }
        vec![FoldedNote {
            note_id: carried.note_id,
            placed: true,
        }]
    }

    /// Read the notes a previous run of this proxy recorded in the ledger,
    /// once: their texts for the fold ([`Self::is_delivered_note`]) and, for
    /// Responses notes, the response each continues ([`Self::carry_into`]).
    /// A ledger that cannot be read leaves both to what this run delivers.
    fn load_ledger(&self) {
        self.ledger_loaded.call_once(|| {
            let Ok(text) = std::fs::read_to_string(self.ledger.path()) else {
                return;
            };
            for line in text.lines() {
                let Ok(record) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                if record["kind"] != LEDGER_KIND_NOTE {
                    continue;
                }
                let (Some(note_id), Some(note)) =
                    (record["note_id"].as_str(), record["note_text"].as_str())
                else {
                    continue;
                };
                if note.is_empty() {
                    continue;
                }
                if let Ok(mut delivered) = self.delivered.lock() {
                    delivered.insert(note_id.to_string(), note_digest(note));
                }
                let response_id =
                    record.pointer("/provider_original/response_id").and_then(Value::as_str);
                if let (true, Some(response_id)) = (
                    record["wire"] == NoteWire::OpenAiResponses.as_str(),
                    response_id,
                ) {
                    if let Ok(mut carried) = self.carried.lock() {
                        carried.insert(
                            response_id.to_string(),
                            CarriedNote {
                                note_id: note_id.to_string(),
                                note: note.to_string(),
                            },
                        );
                    }
                }
            }
        });
    }

    /// Whether `note` (its whole text) under `note_id` is a note this session
    /// was delivered: the fold moves only those out of the model's turn.
    fn is_delivered_note(&self, note_id: &str, note: &str) -> bool {
        self.load_ledger();
        self.delivered
            .lock()
            .ok()
            .is_some_and(|delivered| delivered.get(note_id) == Some(&note_digest(note)))
    }

    /// Phase one: the next batch, not consumed (`None` when there is none).
    async fn peek(&self, route: &Route) -> Result<Option<Batch>, RouteError> {
        match route {
            Route::Database(queue) => {
                let peek = queue
                    .queue
                    .peek_for_reader_above(
                        &queue.org_id,
                        &queue.session_id,
                        PROXY_INJECT_READER,
                        &[MONITOR_DELIVERED_READER],
                        MAX_EVENTS_PER_NOTE,
                    )
                    .await
                    .map_err(|error| {
                        self.warn(format_args!(
                            "cannot read the session's notification queue; no note this time: \
                             {error}"
                        ));
                        RouteError::Failed
                    })?;
                Ok((!peek.events.is_empty()).then(|| Batch {
                    cursor: peek.cursor,
                    start: peek.start,
                    notices: peek.events.iter().map(notice_of).collect(),
                    remaining: peek.remaining,
                }))
            }
            Route::Endpoint(endpoint) => {
                match exchange(endpoint, &DrainRequest::phase(DrainOp::Peek, None, None)).await {
                    Ok(DrainResponse::Peeked {
                        cursor,
                        start,
                        notices,
                        remaining,
                        ..
                    }) => Ok((!notices.is_empty()).then_some(Batch {
                        cursor,
                        start,
                        notices,
                        remaining,
                    })),
                    Ok(other) => {
                        self.warn(format_args!(
                            "the drain endpoint did not answer the peek with a batch; no note \
                             this time: {other:?}"
                        ));
                        Err(RouteError::Failed)
                    }
                    Err(error @ DrainClientError::Unreachable { .. }) => {
                        self.warn(format_args!(
                            "the drain endpoint is unreachable; trying the database: {error}"
                        ));
                        Err(RouteError::Unreachable)
                    }
                    Err(error) => {
                        self.warn(format_args!(
                            "the drain endpoint did not answer the peek; no note this time: \
                             {error}"
                        ));
                        Err(RouteError::Failed)
                    }
                }
            }
        }
    }

    /// Phase two: take the batch a peek showed.
    async fn claim_batch(&self, route: &Route, claim: BatchClaim) -> Claim {
        let outcome = match route {
            Route::Database(queue) => match queue
                .queue
                .claim_unless_monitor_attached(
                    &queue.org_id,
                    &queue.session_id,
                    PROXY_INJECT_READER,
                    claim,
                    chrono::Utc::now(),
                )
                .await
            {
                Ok(ClaimOutcome::Claimed) => ClaimAnswer::Claimed,
                Ok(ClaimOutcome::Lost) => ClaimAnswer::Lost,
                Ok(ClaimOutcome::MonitorAttached) => ClaimAnswer::MonitorAttached,
                Err(error) => {
                    // A failed write transaction committed nothing.
                    self.warn(format_args!(
                        "cannot claim the session's queued events (is the database read-only \
                         to this proxy?); they stay queued: {error}"
                    ));
                    return Claim::NotClaimed;
                }
            },
            Route::Endpoint(endpoint) => {
                let mut request =
                    DrainRequest::phase(DrainOp::Claim, Some(claim.expected), Some(claim.to));
                request.after_monitor_bootstrap = claim.after_monitor_bootstrap;
                match exchange(endpoint, &request).await {
                    Ok(DrainResponse::Claimed { outcome }) => outcome,
                    Ok(other) => {
                        self.warn(format_args!(
                            "the drain endpoint refused the claim; they stay queued: {other:?}"
                        ));
                        return Claim::NotClaimed;
                    }
                    Err(error) => {
                        self.warn(format_args!(
                            "the drain endpoint did not answer the claim: {error}"
                        ));
                        return Claim::Unknown;
                    }
                }
            }
        };
        match outcome {
            ClaimAnswer::Claimed => Claim::Claimed,
            ClaimAnswer::Lost => {
                tracing::info!(
                    component = "llm-api-proxy",
                    operation = OPERATION,
                    session_id = %self.spec.session_id,
                    "another reader of this session claimed the batch first; no note"
                );
                Claim::NotClaimed
            }
            ClaimAnswer::MonitorAttached => {
                tracing::debug!(
                    component = "llm-api-proxy",
                    operation = OPERATION,
                    session_id = %self.spec.session_id,
                    "the session's own ah agent monitor is attached and delivers its events; no note"
                );
                Claim::NotClaimed
            }
        }
    }

    /// Give back a claim (`from` is where it left the position, `to` where it
    /// found it); `true` when the position moved back.
    async fn release(&self, route: &Route, from: u64, to: u64) -> bool {
        match route {
            Route::Database(queue) => queue
                .queue
                .advance_reader_cursor(
                    &queue.org_id,
                    &queue.session_id,
                    PROXY_INJECT_READER,
                    from,
                    to,
                )
                .await
                .unwrap_or(false),
            Route::Endpoint(endpoint) => matches!(
                exchange(
                    endpoint,
                    &DrainRequest::phase(DrainOp::Release, Some(from), Some(to))
                )
                .await,
                Ok(DrainResponse::Released { released: true })
            ),
        }
    }

    fn warn(&self, message: std::fmt::Arguments<'_>) {
        tracing::warn!(
            component = "llm-api-proxy",
            operation = OPERATION,
            session_id = %self.spec.session_id,
            "{message}"
        );
    }

    fn record_note(
        &self,
        prepared: &PreparedNote,
        boundary: &Boundary,
        wire: NoteWire,
        streaming: bool,
        route: &'static str,
    ) -> Result<()> {
        self.ledger
            .append(&self.note_record(prepared, boundary, wire, streaming, route))
    }

    fn log_delivery(&self, prepared: &PreparedNote, wire: NoteWire, streaming: bool, route: &str) {
        tracing::info!(
            component = "llm-api-proxy",
            operation = OPERATION,
            session_id = %self.spec.session_id,
            note_id = %prepared.note_id,
            wire = wire.as_str(),
            streaming,
            route,
            events = prepared.notices.len(),
            first_event = prepared.notices.first().map(|notice| notice.id),
            last_event = prepared.notices.last().map(|notice| notice.id),
            remaining = prepared.remaining,
            "appended an Agent Harbor note to the upstream response"
        );
    }

    fn note_record(
        &self,
        prepared: &PreparedNote,
        boundary: &Boundary,
        wire: NoteWire,
        streaming: bool,
        route: &str,
    ) -> Value {
        let PreparedNote {
            note_id,
            notices,
            remaining,
            note,
            delivered,
        } = prepared;
        json!({
            "schema": LEDGER_SCHEMA,
            "ts": chrono::Utc::now().to_rfc3339(),
            "kind": LEDGER_KIND_NOTE,
            "origin": LEDGER_ORIGIN_INJECTED,
            "session_id": self.spec.session_id,
            "agent": self.spec.agent,
            "agent_version": self.spec.agent_version,
            "wire": wire.as_str(),
            "streaming": streaming,
            "route": route,
            "note_id": note_id,
            "notification_ids": notices.iter().map(|notice| notice.id).collect::<Vec<_>>(),
            "notifications": notices
                .iter()
                .map(|notice| json!({
                    "id": notice.id,
                    "kind": notice.kind,
                    "trust": notice.trust.as_str(),
                }))
                .collect::<Vec<_>>(),
            "remaining": remaining,
            // The provider's response, which the note was added to and did
            // not replace: its bytes reach the agent unchanged and in order
            // around the insertion (or in place of `replaced`, the one
            // provider token a note may stand in for), and the trusted
            // capture keeps them exactly as the provider sent them. The
            // offset counts the provider's (shielded) bytes before the note.
            "note_text": note,
            "provider_original": {
                "response_id": boundary.provider_response_id,
                "modified": false,
                "inserted_at": boundary.provider_offset,
                "offset_unit": boundary.offset_unit,
                "replaced": (!boundary.replaced.is_empty())
                    .then(|| String::from_utf8_lossy(&boundary.replaced).into_owned()),
            },
            "delivered_sha256": hex::encode(Sha256::digest(delivered)),
            "delivered": String::from_utf8_lossy(delivered),
        })
    }

    /// Record the first fold of each note: the evidence that the agent
    /// replayed the note and that the provider was sent the folded form.
    pub fn record_folds(&self, folded: &[FoldedNote], wire: NoteWire) {
        let Ok(mut recorded) = self.recorded_folds.lock() else {
            return;
        };
        for note in folded {
            if !recorded.insert(note.note_id.clone()) {
                continue;
            }
            let record = json!({
                "schema": LEDGER_SCHEMA,
                "ts": chrono::Utc::now().to_rfc3339(),
                "kind": LEDGER_KIND_NOTE_FOLDED,
                "origin": LEDGER_ORIGIN_INJECTED,
                "session_id": self.spec.session_id,
                "wire": wire.as_str(),
                "note_id": note.note_id,
                "placed_in_following_turn": note.placed,
            });
            if let Err(error) = self.ledger.append(&record) {
                tracing::warn!(
                    component = "llm-api-proxy",
                    operation = OPERATION,
                    session_id = %self.spec.session_id,
                    "could not record the fold of a note: {error:#}"
                );
            }
        }
    }
}

/// The digest the fold compares a replayed note's text by.
fn note_digest(note: &str) -> String {
    hex::encode(Sha256::digest(note.as_bytes()))
}

/// What the request side decided for one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestNotes {
    /// Whether delivered notes were folded out of the payload (it changed).
    pub folded: bool,
    /// The wire format a note may be put into on this request's response.
    pub armed: Option<NoteWire>,
}

/// The request side of the note for one request to `endpoint`: fold every
/// delivered note out of `payload` (always, with or without an injector), and
/// decide whether the response may carry one.
pub fn prepare_request(
    injector: Option<&NoteInjector>,
    endpoint: NoteEndpoint,
    payload: &mut Value,
) -> RequestNotes {
    // A proxy that notes this session folds only the notes it delivered (its
    // ledger says which); one that does not cannot tell, and folds every
    // well-formed note so that no proxy path sends the provider a turn
    // carrying Agent Harbor text as the model's.
    let mut folded = match injector {
        Some(injector) => fold_injected_notes_where(endpoint.wire(), payload, &|id, note| {
            injector.is_delivered_note(id, note)
        }),
        None => fold_injected_notes(endpoint.wire(), payload),
    };
    if let Some(injector) = injector {
        if endpoint == NoteEndpoint::Inference(NoteWire::OpenAiResponses) {
            let carried = injector.carry_into(payload, &folded);
            folded.extend(carried);
        }
        injector.record_folds(&folded, endpoint.wire());
    }
    if !folded.is_empty() {
        tracing::debug!(
            component = "llm-api-proxy",
            operation = OPERATION,
            folded = folded.len(),
            "folded delivered Agent Harbor notes out of the model's turns"
        );
    }
    RequestNotes {
        folded: !folded.is_empty(),
        armed: injector.and_then(|injector| injector.arm(endpoint, payload)),
    }
}

/// One output of [`ResponseNoteStage`], in stream order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageOutput {
    /// Provider bytes, unchanged.
    Provider(Vec<u8>),
    /// A note's bytes, which no provider-side transform (secret rehydration)
    /// may touch.
    Note(Vec<u8>),
}

/// The response side for one armed response: provider bytes in, provider
/// bytes and at most one note out.
#[derive(Debug)]
pub struct ResponseNoteStage {
    injector: Arc<NoteInjector>,
    noter: ResponseNoter,
    wire: NoteWire,
    streaming: bool,
}

impl ResponseNoteStage {
    /// The stage for an armed `wire` response with this status and these
    /// headers, or `None` when the body is not one a note can go into: not a
    /// success, a `Content-Encoding` other than identity (the bytes are not
    /// readable here, and re-encoding them is not this stage's place), or a
    /// content type that is neither an SSE stream nor JSON.
    pub fn for_response(
        injector: Arc<NoteInjector>,
        wire: NoteWire,
        status: u16,
        content_type: Option<&str>,
        content_encoding: Option<&str>,
    ) -> Option<Self> {
        if !(200..300).contains(&status) {
            return None;
        }
        if content_encoding.is_some_and(|encoding| {
            let encoding = encoding.trim();
            !encoding.is_empty() && !encoding.eq_ignore_ascii_case("identity")
        }) {
            tracing::debug!(
                component = "llm-api-proxy",
                operation = OPERATION,
                session_id = %injector.spec.session_id,
                "the response is content-encoded; no note on it"
            );
            return None;
        }
        let content_type = content_type.unwrap_or_default().to_ascii_lowercase();
        let streaming = if content_type.contains("text/event-stream") {
            true
        } else if content_type.contains("json") {
            false
        } else {
            return None;
        };
        Some(Self {
            injector,
            noter: ResponseNoter::new(wire, streaming),
            wire,
            streaming,
        })
    }

    /// Feed the next provider chunk.
    pub async fn push(&mut self, chunk: &[u8]) -> Vec<StageOutput> {
        let pieces = self.noter.push(chunk);
        self.resolve(pieces).await
    }

    /// The provider stream ended.
    pub async fn finish(&mut self) -> Vec<StageOutput> {
        let pieces = self.noter.finish();
        self.resolve(pieces).await
    }

    async fn resolve(&self, pieces: Vec<Piece>) -> Vec<StageOutput> {
        let mut outputs = Vec::with_capacity(pieces.len());
        for piece in pieces {
            match piece {
                Piece::Provider(bytes) => outputs.push(StageOutput::Provider(bytes)),
                Piece::Boundary(boundary) => {
                    match self.injector.note_at(&boundary, self.wire, self.streaming).await {
                        Some(note) => outputs.push(StageOutput::Note(note)),
                        None if boundary.replaced.is_empty() => {}
                        None => outputs.push(StageOutput::Provider(boundary.replaced.clone())),
                    }
                }
            }
        }
        outputs
    }
}

/// A complete response body with the note put at its boundary, for a proxy
/// path that holds the whole response (the managed proxy). `None` when
/// nothing was added.
pub async fn note_complete_body(
    injector: Arc<NoteInjector>,
    wire: NoteWire,
    event_stream: bool,
    body: &[u8],
) -> Option<Vec<u8>> {
    let content_type = if event_stream {
        "text/event-stream"
    } else {
        "application/json"
    };
    let mut stage = ResponseNoteStage::for_response(injector, wire, 200, Some(content_type), None)?;
    let mut outputs = stage.push(body).await;
    outputs.extend(stage.finish().await);
    if !outputs.iter().any(|output| matches!(output, StageOutput::Note(_))) {
        return None;
    }
    let mut noted = Vec::with_capacity(body.len() + 4096);
    for output in outputs {
        match output {
            StageOutput::Provider(bytes) | StageOutput::Note(bytes) => noted.extend(bytes),
        }
    }
    Some(noted)
}
