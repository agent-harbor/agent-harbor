// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Item-scoped response assembler.
//!
//! [`ItemAssembler`] consumes one decoded response body in arbitrary chunks
//! and emits, in stream order, every raw frame with the eligible item
//! representations it carries, every completed immutable [`LogicalItem`], and
//! every typed failure. It is the "complete logical item buffer" of
//! `specs/Active-Proxy.md`:
//!
//! * Buffering is **item-scoped**: a frame carries only the eligible items it
//!   represents; frames of unrelated text, opaque items, lifecycle, and
//!   already completed items carry nothing that is still open, so a
//!   [`crate::ReleaseGate`] releases them as soon as stream order allows.
//! * Every repeated representation of an eligible item (start, deltas,
//!   `done` snapshots, terminal events, later echoes) is attributed to the
//!   item and cross-checked; disagreement is a typed failure.
//! * Parallel items are routed independently by provider item ID, call ID,
//!   and provider index; identifiers never cross between items.
//! * Limits are mandatory and typed. A partial, truncated, or over-limit item
//!   is failed and is never emitted as [`AssemblyEvent::ItemCompleted`].
//! * The assembler is deterministic: the same body split at any byte
//!   boundaries yields the same event sequence.
//!
//! Time is injected (`now`) so the buffering-duration limit is testable and
//! the assembler never reads a clock.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use ah_domain_types::active_proxy::ItemKind;
use serde_json::Value;

use crate::event::{
    AbortCause, AssemblyEvent, CarriedRepresentation, FrameCarrier, FrameKind, FrameRecord,
    ItemFailure, ItemFailureKind, MessageKind, StreamFailure, StreamFailureKind, UndecodableCause,
    UndecodedTerminal,
};
use crate::item::{
    ArgumentCarrier, ByteSpan, FrameId, ItemBody, ItemIdentity, ItemRef, JsonArguments,
    LifecycleEvent, LifecycleKind, LogicalItem, NormalizedUsage, Representation,
    RepresentationRole, TextChannel, TextItem, ToolCallItem, ToolInput, Transport, UsageReport,
    WireFormat,
};
use crate::json_span;
use crate::limits::{AssemblyLimits, JsonShapeMeter, LimitKind, LimitViolation, meter_document};
use crate::plain_json;
use crate::sse::{FrameOverflow, Residual, SseEvent, SseFramer};
use crate::wire::{Decoder, websocket_terminal_event};

/// Which item kinds are eligible for buffering and assembly.
///
/// Eligibility comes from the session's applicability filters (M4). Items of
/// other kinds are routed (so their events are never mistaken for orphans) but
/// never buffered: their frames carry nothing and stream through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemSelection {
    /// Assemble tool calls.
    pub tool_calls: bool,
    /// Assemble text items.
    pub text: bool,
}

impl ItemSelection {
    /// Tool calls only: the initial Active Proxy correction target.
    pub const TOOL_CALLS: Self = Self {
        tool_calls: true,
        text: false,
    };
    /// Tool calls and text.
    pub const ALL: Self = Self {
        tool_calls: true,
        text: true,
    };

    fn selects(self, kind: ItemKind) -> bool {
        match kind {
            ItemKind::ToolCall => self.tool_calls,
            ItemKind::Text => self.text,
        }
    }
}

/// Provider routing key of one item within a response. Keys are
/// format-specific and never compared across formats.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    /// OpenAI Chat `tool_calls[].index` within a choice.
    ChatTool { choice: u32, index: u32 },
    /// OpenAI Chat `content` / `refusal` of a choice.
    ChatText { choice: u32, channel: TextChannel },
    /// OpenAI Chat legacy `function_call` of a choice.
    ChatLegacyFunction { choice: u32 },
    /// Responses output item by provider `item_id`.
    Item(String),
    /// Responses message content part.
    ItemPart { item_id: String, content_index: u32 },
    /// Anthropic content block by `index`.
    Block(u32),
    /// Gemini function call by candidate and ordinal.
    GeminiCall { candidate: u32, ordinal: u32 },
    /// Gemini text run by candidate and ordinal.
    GeminiText { candidate: u32, ordinal: u32 },
}

impl Key {
    fn describe(&self) -> String {
        match self {
            Key::ChatTool { choice, index } => format!("choice {choice} tool_calls[{index}]"),
            Key::ChatText { choice, channel } => format!("choice {choice} {channel:?} text"),
            Key::ChatLegacyFunction { choice } => format!("choice {choice} function_call"),
            Key::Item(id) => format!("item {id}"),
            Key::ItemPart {
                item_id,
                content_index,
            } => {
                format!("item {item_id} content[{content_index}]")
            }
            Key::Block(index) => format!("content block {index}"),
            Key::GeminiCall { candidate, ordinal } => {
                format!("candidate {candidate} functionCall #{ordinal}")
            }
            Key::GeminiText { candidate, ordinal } => {
                format!("candidate {candidate} text run #{ordinal}")
            }
        }
    }
}

/// How a newly opened item is shaped.
#[derive(Clone, Debug)]
pub(crate) enum OpenSpec {
    /// Tool call with JSON arguments carried as `carrier`, or free-form input
    /// when `carrier` is `None`.
    Tool {
        name: String,
        carrier: Option<ArgumentCarrier>,
    },
    /// Text item.
    Text { channel: TextChannel },
}

impl OpenSpec {
    fn kind(&self) -> ItemKind {
        match self {
            OpenSpec::Tool { .. } => ItemKind::ToolCall,
            OpenSpec::Text { .. } => ItemKind::Text,
        }
    }
}

/// How an item's own terminal representation resolves it.
#[derive(Clone, Debug)]
pub(crate) enum Outcome {
    /// The item is complete.
    Complete,
    /// The item's content is final, but completion needs later proof that the
    /// provider did not cut it off (Anthropic `max_tokens`).
    AwaitConfirmation,
    /// The item failed.
    Fail(ItemFailureKind),
}

#[derive(Debug)]
enum SlotState {
    Open,
    AwaitingConfirmation,
    Completed,
    Failed,
}

#[derive(Debug)]
struct Slot {
    item_ref: ItemRef,
    key: Key,
    identity: ItemIdentity,
    spec: OpenSpec,
    state: SlotState,
    content: String,
    streamed: bool,
    meter: JsonShapeMeter,
    representations: Vec<Representation>,
    buffered_bytes: u64,
    opened_at: Instant,
}

impl Slot {
    fn is_open(&self) -> bool {
        matches!(
            self.state,
            SlotState::Open | SlotState::AwaitingConfirmation
        )
    }

    fn metered(&self) -> bool {
        matches!(
            self.spec,
            OpenSpec::Tool {
                carrier: Some(_),
                ..
            }
        )
    }
}

#[derive(Debug, Clone, Copy)]
enum Route {
    /// A non-selected or opaque item: routed but never buffered.
    Ignored,
    /// Index into `ItemTable::slots`.
    Slot(usize),
}

/// Per-response item state shared by every decoder.
#[derive(Debug)]
pub(crate) struct ItemTable {
    format: WireFormat,
    transport: Transport,
    limits: AssemblyLimits,
    selection: ItemSelection,
    slots: Vec<Slot>,
    routes: HashMap<Key, Route>,
    open: usize,
}

impl ItemTable {
    fn new(
        format: WireFormat,
        transport: Transport,
        limits: AssemblyLimits,
        selection: ItemSelection,
    ) -> Self {
        Self {
            format,
            transport,
            limits,
            selection,
            slots: Vec::new(),
            routes: HashMap::new(),
            open: 0,
        }
    }

    fn fail_slot(
        &mut self,
        index: usize,
        kind: ItemFailureKind,
        detected_at: Option<FrameId>,
        events: &mut Vec<AssemblyEvent>,
    ) {
        let slot = &mut self.slots[index];
        if !slot.is_open() {
            return;
        }
        slot.state = SlotState::Failed;
        slot.content = String::new();
        slot.representations = Vec::new();
        self.open -= 1;
        events.push(AssemblyEvent::ItemFailed(ItemFailure {
            item: slot.item_ref,
            identity: slot.identity.clone(),
            kind,
            detected_at,
        }));
    }

    fn open_indices(&self) -> Vec<usize> {
        (0..self.slots.len()).filter(|&i| self.slots[i].is_open()).collect()
    }

    fn expire(&mut self, now: Instant, events: &mut Vec<AssemblyEvent>) {
        let maximum = self.limits.max_buffering;
        for index in self.open_indices() {
            let elapsed = now.saturating_duration_since(self.slots[index].opened_at);
            if elapsed > maximum {
                let violation = LimitViolation::new(
                    LimitKind::BufferingDuration,
                    duration_millis(maximum),
                    duration_millis(elapsed),
                );
                self.fail_slot(
                    index,
                    ItemFailureKind::LimitExceeded(violation),
                    None,
                    events,
                );
            }
        }
    }

    fn fail_all_open(
        &mut self,
        kind: &ItemFailureKind,
        detected_at: Option<FrameId>,
        events: &mut Vec<AssemblyEvent>,
    ) {
        for index in self.open_indices() {
            self.fail_slot(index, kind.clone(), detected_at, events);
        }
    }
}

fn duration_millis(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Decoding context for one frame: the item table plus the frame's
/// accumulated carried representations and caused events.
pub(crate) struct FrameCx<'a> {
    table: &'a mut ItemTable,
    frame: FrameId,
    /// Raw frame length charged once per carried item (SSE); zero for a JSON
    /// body, whose items are charged their exact value spans.
    frame_bytes: u64,
    /// JSON body text, when spans are resolvable.
    document: Option<&'a str>,
    now: Instant,
    response_id: Option<String>,
    carries: Vec<CarriedRepresentation>,
    charged: HashSet<ItemRef>,
    events: Vec<AssemblyEvent>,
}

impl<'a> FrameCx<'a> {
    /// Record the response identifier seen in this response.
    pub(crate) fn set_response_id(&mut self, response_id: Option<String>) {
        if response_id.is_some() {
            self.response_id = response_id;
        }
    }

    /// Identity with the response identifier filled in.
    pub(crate) fn identity(
        &self,
        item_id: Option<String>,
        call_id: Option<String>,
        position: crate::item::ItemPosition,
    ) -> ItemIdentity {
        ItemIdentity {
            response_id: self.response_id.clone(),
            item_id,
            call_id,
            position,
        }
    }

    pub(crate) fn lifecycle(&mut self, kind: LifecycleKind, detail: Option<String>) {
        self.events.push(AssemblyEvent::Lifecycle(LifecycleEvent {
            frame: self.frame,
            kind,
            response_id: self.response_id.clone(),
            detail,
        }));
    }

    pub(crate) fn usage(&mut self, provider_fields: &Value, normalized: NormalizedUsage) {
        self.events.push(AssemblyEvent::Usage(UsageReport {
            frame: self.frame,
            provider_fields: provider_fields.clone(),
            normalized,
        }));
    }

    fn route(&self, key: &Key) -> Option<Route> {
        self.table.routes.get(key).copied()
    }

    /// Whether `key` routes to an eligible item that is still open.
    pub(crate) fn is_open(&self, key: &Key) -> bool {
        matches!(self.route(key), Some(Route::Slot(i)) if self.table.slots[i].is_open())
    }

    /// Whether `key` is known at all (eligible, failed, completed, or ignored).
    pub(crate) fn is_known(&self, key: &Key) -> bool {
        self.table.routes.contains_key(key)
    }

    /// Whether `key` routes to an eligible item slot (open, failed, or
    /// completed), as opposed to an ignored item or nothing.
    pub(crate) fn has_slot(&self, key: &Key) -> bool {
        matches!(self.route(key), Some(Route::Slot(_)))
    }

    /// Keys of every eligible item that is still open, in opening order.
    pub(crate) fn open_keys(&self) -> Vec<Key> {
        self.table
            .slots
            .iter()
            .filter(|slot| slot.is_open())
            .map(|slot| slot.key.clone())
            .collect()
    }

    /// Keys of every eligible item awaiting completion proof.
    pub(crate) fn awaiting_keys(&self) -> Vec<Key> {
        self.table
            .slots
            .iter()
            .filter(|slot| matches!(slot.state, SlotState::AwaitingConfirmation))
            .map(|slot| slot.key.clone())
            .collect()
    }

    /// Register a non-eligible or opaque item so that its later events are
    /// routed rather than treated as orphans.
    pub(crate) fn ignore(&mut self, key: Key) {
        self.table.routes.entry(key).or_insert(Route::Ignored);
    }

    fn span_of(&self, pointer: &str) -> Option<ByteSpan> {
        let document = self.document?;
        let (start, end) = json_span::value_span(document, pointer)?;
        Some(ByteSpan {
            start: start as u64,
            end: end as u64,
        })
    }

    /// Exact source text of the value at `pointer` in the current document or
    /// SSE payload.
    pub(crate) fn raw_text(&self, payload: &str, pointer: &str) -> Option<String> {
        json_span::value_text(self.document.unwrap_or(payload), pointer).map(str::to_owned)
    }

    /// Attribute this frame to slot `index` and charge its bytes.
    fn carry(&mut self, index: usize, role: RepresentationRole, pointer: &str) {
        let span = self.span_of(pointer);
        let slot_ref = self.table.slots[index].item_ref;
        self.carries.push(CarriedRepresentation {
            item: slot_ref,
            role,
            pointer: pointer.to_owned(),
        });
        if !self.table.slots[index].is_open() {
            return;
        }
        // Charge each frame once per item: the whole SSE event, or for a JSON
        // body (the only frame with resolvable spans) the exact span of the
        // item's first, outermost representation.
        let charge = if self.charged.insert(slot_ref) {
            span.map_or(self.frame_bytes, |span| span.len())
        } else {
            0
        };
        let slot = &mut self.table.slots[index];
        slot.representations.push(Representation {
            frame: self.frame,
            role,
            pointer: pointer.to_owned(),
            value_span: span,
        });
        slot.buffered_bytes += charge;
        let maximum = self.table.limits.max_item_bytes;
        if slot.buffered_bytes > maximum {
            let violation = LimitViolation::new(LimitKind::ItemBytes, maximum, slot.buffered_bytes);
            self.fail_index(index, ItemFailureKind::LimitExceeded(violation));
        }
    }

    fn fail_index(&mut self, index: usize, kind: ItemFailureKind) {
        let frame = Some(self.frame);
        self.table.fail_slot(index, kind, frame, &mut self.events);
    }

    /// Fail the item at `key`, if it is open.
    pub(crate) fn fail(&mut self, key: &Key, kind: ItemFailureKind) {
        if let Some(Route::Slot(index)) = self.route(key) {
            self.fail_index(index, kind);
        }
    }

    /// Fail every open eligible item.
    pub(crate) fn fail_all_open(&mut self, kind: &ItemFailureKind) {
        let frame = Some(self.frame);
        self.table.fail_all_open(kind, frame, &mut self.events);
    }

    /// Allocate a slot for `key`. The caller has checked that `key` is new.
    fn allocate(&mut self, key: Key, identity: ItemIdentity, spec: OpenSpec) -> usize {
        let index = self.table.slots.len();
        let item_ref = ItemRef(u32::try_from(index).unwrap_or(u32::MAX));
        self.table.slots.push(Slot {
            item_ref,
            key: key.clone(),
            identity,
            spec,
            state: SlotState::Open,
            content: String::new(),
            streamed: false,
            meter: JsonShapeMeter::new(),
            representations: Vec::new(),
            buffered_bytes: 0,
            opened_at: self.now,
        });
        self.table.open += 1;
        self.table.routes.insert(key, Route::Slot(index));
        index
    }

    /// Open a new item. Returns whether an eligible slot now exists for `key`.
    pub(crate) fn open(
        &mut self,
        key: Key,
        identity: ItemIdentity,
        spec: OpenSpec,
        role: RepresentationRole,
        pointer: &str,
    ) -> bool {
        match self.route(&key) {
            // A second start for the same provider key: the provider reused
            // an item identifier inside one response. An open item fails; a
            // completed one is immutable, so the reuse is reported as a
            // conflict of that item (its transaction must not commit).
            Some(Route::Slot(index)) => {
                self.carry(index, role, pointer);
                if matches!(self.table.slots[index].state, SlotState::Completed) {
                    let detail = format!("{} restarted after completion", key.describe());
                    self.conflict(index, detail);
                } else {
                    self.fail_index(
                        index,
                        ItemFailureKind::IdentifierConflict {
                            identifier: key.describe(),
                        },
                    );
                }
                return true;
            }
            Some(Route::Ignored) => {
                if !self.table.selection.selects(spec.kind()) {
                    return false;
                }
                // An eligible item reuses the key of an earlier opaque or
                // non-selected item (a reasoning item's id, a thinking
                // block's index). Treating it as that ignored item would let
                // it stream unbuffered with no typed decision; instead it gets
                // its own slot, which fails at once, so every later frame of
                // it stays attributed and held until the failure is resolved.
                let index = self.allocate(key.clone(), identity, spec);
                self.carry(index, role, pointer);
                self.fail_index(
                    index,
                    ItemFailureKind::IdentifierConflict {
                        identifier: key.describe(),
                    },
                );
                return true;
            }
            None => {}
        }
        if !self.table.selection.selects(spec.kind()) {
            self.ignore(key);
            return false;
        }
        // Only tool calls own unique identifiers: the text parts of one
        // Responses message legitimately share the message's item id.
        let conflict = match spec {
            OpenSpec::Tool { .. } => self.identifier_conflict(&identity),
            OpenSpec::Text { .. } => None,
        };
        let open_before = self.table.open;
        let index = self.allocate(key, identity, spec);
        self.carry(index, role, pointer);
        if let Some(identifier) = conflict {
            self.fail_index(index, ItemFailureKind::IdentifierConflict { identifier });
        } else if open_before >= self.table.limits.max_open_items as usize {
            let violation = LimitViolation::new(
                LimitKind::OpenItems,
                u64::from(self.table.limits.max_open_items),
                open_before as u64 + 1,
            );
            self.fail_index(index, ItemFailureKind::LimitExceeded(violation));
        }
        true
    }

    /// Another eligible item of this response already uses one of the
    /// identifiers.
    fn identifier_conflict(&self, identity: &ItemIdentity) -> Option<String> {
        let tools = self
            .table
            .slots
            .iter()
            .filter(|slot| matches!(slot.spec, OpenSpec::Tool { .. }));
        tools.into_iter().find_map(|slot| {
            let theirs = &slot.identity;
            if identity.call_id.is_some() && identity.call_id == theirs.call_id {
                return identity.call_id.clone();
            }
            if identity.item_id.is_some() && identity.item_id == theirs.item_id {
                return identity.item_id.clone();
            }
            None
        })
    }

    /// The provider represented an item in a way the assembler cannot
    /// assemble completely. The item (opened if new) fails as unsupported.
    pub(crate) fn unsupported(
        &mut self,
        key: Key,
        identity: ItemIdentity,
        spec: OpenSpec,
        detail: String,
        pointer: &str,
    ) {
        match self.route(&key) {
            Some(Route::Slot(index)) => self.carry(index, RepresentationRole::Delta, pointer),
            // A new item, or an eligible one reusing an ignored item's key
            // (which `open` fails as an identifier conflict).
            Some(Route::Ignored) | None => {
                if !self.open(
                    key.clone(),
                    identity,
                    spec,
                    RepresentationRole::Start,
                    pointer,
                ) {
                    return;
                }
            }
        }
        self.fail(&key, ItemFailureKind::UnsupportedRepresentation { detail });
    }

    /// Resolve `key` for a content-bearing representation; an unknown key
    /// becomes a failed orphan slot so every later frame stays attributed.
    fn resolve_for_content(&mut self, key: &Key, orphan_spec: OpenSpec) -> Option<usize> {
        match self.route(key) {
            Some(Route::Slot(index)) => Some(index),
            Some(Route::Ignored) => None,
            None => {
                if !self.table.selection.selects(orphan_spec.kind()) {
                    self.ignore(key.clone());
                    return None;
                }
                let identity = self.identity(None, None, Default::default());
                let index = self.allocate(key.clone(), identity, orphan_spec);
                self.fail_index(
                    index,
                    ItemFailureKind::OrphanRepresentation {
                        detail: key.describe(),
                    },
                );
                Some(index)
            }
        }
    }

    /// Append a content fragment (tool arguments / input, or text).
    pub(crate) fn append(
        &mut self,
        key: &Key,
        orphan_spec: OpenSpec,
        fragment: &str,
        pointer: &str,
    ) {
        let Some(index) = self.resolve_for_content(key, orphan_spec) else {
            return;
        };
        match self.table.slots[index].state {
            SlotState::Open => {}
            SlotState::AwaitingConfirmation => {
                self.carry(index, RepresentationRole::Delta, pointer);
                self.fail_index(
                    index,
                    ItemFailureKind::InconsistentRepresentation {
                        detail: format!("content after the terminal event of {}", key.describe()),
                    },
                );
                return;
            }
            SlotState::Completed => {
                self.carry(index, RepresentationRole::Echo, pointer);
                self.conflict(
                    index,
                    format!("content after completion of {}", key.describe()),
                );
                return;
            }
            SlotState::Failed => {
                self.carry(index, RepresentationRole::Delta, pointer);
                return;
            }
        }
        self.carry(index, RepresentationRole::Delta, pointer);
        if !self.table.slots[index].is_open() {
            return;
        }
        let limits = self.table.limits;
        let slot = &mut self.table.slots[index];
        slot.streamed = true;
        slot.content.push_str(fragment);
        if slot.metered() {
            if let Err(violation) = slot.meter.feed(
                fragment.as_bytes(),
                limits.max_json_depth,
                limits.max_json_tokens,
            ) {
                self.fail_index(index, ItemFailureKind::LimitExceeded(violation));
            }
        }
    }

    /// A complete snapshot of an item's content. It must equal any streamed
    /// content; otherwise it defines the content. For a completed item it is
    /// an echo checked against the immutable item.
    pub(crate) fn snapshot(
        &mut self,
        key: &Key,
        orphan_spec: OpenSpec,
        content: &str,
        role: RepresentationRole,
        pointer: &str,
    ) {
        let Some(index) = self.resolve_for_content(key, orphan_spec) else {
            return;
        };
        if matches!(self.table.slots[index].state, SlotState::Completed) {
            self.echo_index(index, Some(content), pointer);
            return;
        }
        self.carry(index, role, pointer);
        if !self.table.slots[index].is_open() {
            return;
        }
        let limits = self.table.limits;
        let slot = &mut self.table.slots[index];
        if slot.streamed || matches!(slot.state, SlotState::AwaitingConfirmation) {
            if slot.content != content {
                let detail = format!("{role:?} content differs from assembled {}", key.describe());
                self.fail_index(
                    index,
                    ItemFailureKind::InconsistentRepresentation { detail },
                );
            }
            return;
        }
        slot.streamed = true;
        slot.content = content.to_owned();
        if slot.metered() {
            if let Err(violation) = slot.meter.feed(
                content.as_bytes(),
                limits.max_json_depth,
                limits.max_json_tokens,
            ) {
                self.fail_index(index, ItemFailureKind::LimitExceeded(violation));
            }
        }
    }

    /// Default content for an item that received no content fragments
    /// (Anthropic `tool_use` whose input stayed the start event's `{}`).
    pub(crate) fn default_content(&mut self, key: &Key, content: &str) {
        let Some(Route::Slot(index)) = self.route(key) else {
            return;
        };
        let limits = self.table.limits;
        let slot = &mut self.table.slots[index];
        if !slot.is_open() || !slot.content.is_empty() {
            return;
        }
        slot.content = content.to_owned();
        if slot.metered() {
            if let Err(violation) = slot.meter.feed(
                content.as_bytes(),
                limits.max_json_depth,
                limits.max_json_tokens,
            ) {
                self.fail_index(index, ItemFailureKind::LimitExceeded(violation));
            }
        }
    }

    /// Check a restated identifier or name; a different value is a conflict.
    pub(crate) fn check_field(&mut self, key: &Key, field: Field, value: &str) {
        let Some(Route::Slot(index)) = self.route(key) else {
            return;
        };
        let slot = &self.table.slots[index];
        let current = match field {
            Field::Name => match &slot.spec {
                OpenSpec::Tool { name, .. } => Some(name.as_str()),
                OpenSpec::Text { .. } => None,
            },
            Field::CallId => slot.identity.call_id.as_deref(),
        };
        if current.is_some_and(|current| current == value) {
            return;
        }
        let detail = format!("{field:?} {value:?} restated for {}", key.describe());
        match slot.state {
            SlotState::Completed => self.conflict(index, detail),
            _ => self.fail_index(
                index,
                ItemFailureKind::IdentifierConflict { identifier: detail },
            ),
        }
    }

    /// The item's own terminal representation.
    pub(crate) fn terminal(
        &mut self,
        key: &Key,
        role: RepresentationRole,
        pointer: &str,
        outcome: Outcome,
    ) {
        let Some(Route::Slot(index)) = self.route(key) else {
            return;
        };
        if matches!(self.table.slots[index].state, SlotState::Completed) {
            self.echo_index(index, None, pointer);
            return;
        }
        self.carry(index, role, pointer);
        if !self.table.slots[index].is_open() {
            return;
        }
        match outcome {
            Outcome::Complete => self.complete_index(index),
            Outcome::AwaitConfirmation => {
                self.table.slots[index].state = SlotState::AwaitingConfirmation;
            }
            Outcome::Fail(kind) => self.fail_index(index, kind),
        }
    }

    /// Resolve an item awaiting completion proof.
    pub(crate) fn resolve_awaiting(&mut self, key: &Key, outcome: Outcome) {
        let Some(Route::Slot(index)) = self.route(key) else {
            return;
        };
        if !matches!(
            self.table.slots[index].state,
            SlotState::AwaitingConfirmation
        ) {
            return;
        }
        match outcome {
            Outcome::Complete => self.complete_index(index),
            Outcome::AwaitConfirmation => {}
            Outcome::Fail(kind) => self.fail_index(index, kind),
        }
    }

    /// A later restatement of an item (`response.completed`, message
    /// `output_item.done`). `content` is checked when present.
    pub(crate) fn echo(&mut self, key: &Key, content: Option<&str>, pointer: &str) {
        let Some(Route::Slot(index)) = self.route(key) else {
            return;
        };
        self.echo_index(index, content, pointer);
    }

    fn echo_index(&mut self, index: usize, content: Option<&str>, pointer: &str) {
        match self.table.slots[index].state {
            SlotState::Completed => {
                self.carry(index, RepresentationRole::Echo, pointer);
                let slot = &self.table.slots[index];
                if let Some(content) = content {
                    if slot.content != content {
                        let detail = format!("echo differs from completed {}", slot.key.describe());
                        self.conflict(index, detail);
                    }
                }
            }
            SlotState::Failed => self.carry(index, RepresentationRole::Echo, pointer),
            SlotState::Open | SlotState::AwaitingConfirmation => {
                // An echo of an item that never saw its own terminal event:
                // the item's stream is incomplete.
                self.carry(index, RepresentationRole::Echo, pointer);
                let detail = format!(
                    "response restated {} before its terminal event",
                    self.table.slots[index].key.describe()
                );
                self.fail_index(index, ItemFailureKind::Truncated { detail });
            }
        }
    }

    fn conflict(&mut self, index: usize, detail: String) {
        self.events.push(AssemblyEvent::RepresentationConflict {
            item: self.table.slots[index].item_ref,
            frame: self.frame,
            detail,
        });
    }

    fn complete_index(&mut self, index: usize) {
        let format = self.table.format;
        let transport = self.table.transport;
        let slot = &mut self.table.slots[index];
        let content = slot.content.clone();
        let body = match &slot.spec {
            OpenSpec::Tool {
                name,
                carrier: Some(carrier),
            } => ItemBody::ToolCall(ToolCallItem {
                name: name.clone(),
                input: ToolInput::Json(JsonArguments::new(content, *carrier)),
            }),
            OpenSpec::Tool {
                name,
                carrier: None,
            } => ItemBody::ToolCall(ToolCallItem {
                name: name.clone(),
                input: ToolInput::Freeform { text: content },
            }),
            OpenSpec::Text { channel } => ItemBody::Text(TextItem {
                channel: *channel,
                text: content,
            }),
        };
        let item = LogicalItem {
            item_ref: slot.item_ref,
            format,
            transport,
            identity: slot.identity.clone(),
            body,
            representations: std::mem::take(&mut slot.representations),
            buffered_bytes: slot.buffered_bytes,
        };
        slot.state = SlotState::Completed;
        self.table.open -= 1;
        self.events.push(AssemblyEvent::ItemCompleted(Arc::new(item)));
    }
}

/// Restated field checked by [`FrameCx::check_field`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum Field {
    Name,
    CallId,
}

#[derive(Debug)]
enum Input {
    Sse(SseFramer),
    Json {
        body: Vec<u8>,
    },
    /// Complete WebSocket messages: nothing is ever buffered between them.
    Messages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Decoding,
    Bypass,
    Finished,
}

/// Item-scoped assembler for one response body.
#[derive(Debug)]
pub struct ItemAssembler {
    table: ItemTable,
    input: Input,
    decoder: Decoder,
    mode: Mode,
    next_frame: u64,
    next_offset: u64,
    first_byte_at: Option<Instant>,
    response_id: Option<String>,
}

impl ItemAssembler {
    /// Assembler for one response of `format` delivered over `transport`.
    pub fn new(
        format: WireFormat,
        transport: Transport,
        limits: AssemblyLimits,
        selection: ItemSelection,
    ) -> Self {
        let input = match transport {
            Transport::Sse => Input::Sse(SseFramer::new(limits.max_frame_bytes)),
            Transport::Json => Input::Json { body: Vec::new() },
            Transport::WebSocket => Input::Messages,
        };
        Self {
            table: ItemTable::new(format, transport, limits, selection),
            input,
            decoder: Decoder::new(format),
            mode: Mode::Decoding,
            next_frame: 0,
            next_offset: 0,
            first_byte_at: None,
            response_id: None,
        }
    }

    /// Wire format.
    pub fn format(&self) -> WireFormat {
        self.table.format
    }

    /// Transport.
    pub fn transport(&self) -> Transport {
        self.table.transport
    }

    /// Eligible items currently buffered.
    pub fn open_items(&self) -> usize {
        self.table.open
    }

    /// Whether the response ended: [`ItemAssembler::finish`] or
    /// [`ItemAssembler::abort`] was called, or, for a WebSocket response, its
    /// terminal event (decoded or not) or a close message arrived. Later
    /// input is passed through as [`FrameKind::Bypass`]; on a WebSocket
    /// connection it belongs to the next response.
    pub fn is_finished(&self) -> bool {
        self.mode == Mode::Finished
    }

    /// Consume the next chunk of the decoded response body received at `now`.
    /// A WebSocket assembler takes [`ItemAssembler::push_message`] instead;
    /// a byte chunk fails its stream as a typed transport mismatch.
    pub fn push(&mut self, chunk: &[u8], now: Instant) -> Vec<AssemblyEvent> {
        let mut events = Vec::new();
        if chunk.is_empty() && self.mode == Mode::Decoding {
            self.poll_into(now, &mut events);
            return events;
        }
        if self.mode == Mode::Decoding && matches!(self.input, Input::Messages) {
            self.transport_mismatch(Transport::Sse, &mut events);
        }
        if self.mode != Mode::Decoding {
            self.bypass(chunk.to_vec(), FrameCarrier::Body, &mut events);
            return events;
        }
        self.first_byte_at.get_or_insert(now);
        match &mut self.input {
            Input::Sse(framer) => {
                let (blocks, overflow) = framer.push(chunk);
                self.process_blocks(blocks, now, &mut events);
                if let Some(overflow) = overflow {
                    self.overflow(overflow, &mut events);
                }
            }
            Input::Json { body } => {
                body.extend_from_slice(chunk);
                self.check_json_body(now, &mut events);
            }
            Input::Messages => {}
        }
        events
    }

    /// Consume one complete WebSocket message of `kind` received at `now`
    /// (`ItemAssembler::push_websocket` converts the MITM's message type).
    ///
    /// A text or binary message is one provider event, decoded exactly like
    /// an SSE `data` payload. Ping and pong are [`FrameKind::Control`] frames
    /// that carry nothing. The response ends at its terminal event
    /// (`response.completed`, `response.incomplete`, `response.failed`, or
    /// an `error` event) or at a close message: every item still open fails
    /// as truncated, exactly as at the end of an HTTP body. A message larger
    /// than [`AssemblyLimits::max_frame_bytes`] fails the stream into
    /// lossless pass-through. A response whose stream failed still ends at a
    /// close message or at a message the decoder would read as its terminal
    /// event, so the next response on the connection gets a fresh assembler.
    ///
    /// The same holds for a message the decoder refuses as undecodable (over
    /// [`AssemblyLimits::max_json_depth`] or
    /// [`AssemblyLimits::max_json_tokens`], or malformed): it is preserved
    /// verbatim as a [`FrameKind::Undecodable`] frame, every open item fails
    /// with it (typed, as [`ItemFailureKind::LimitExceeded`] for a limit), and
    /// when that same terminal predicate reads it as the terminal event the
    /// response ends with an [`AssemblyEvent::UndecodedTerminal`] recording
    /// what the undecoded event's lifecycle, usage and identifiers would
    /// have reported. So a WebSocket response always ends at a message the
    /// predicate reads as terminal, whatever the decode outcome.
    /// Every message, an empty one included, is exactly one frame.
    pub fn push_message(
        &mut self,
        kind: MessageKind,
        payload: &[u8],
        now: Instant,
    ) -> Vec<AssemblyEvent> {
        let carrier = FrameCarrier::Message(kind);
        let mut events = Vec::new();
        if self.mode == Mode::Decoding && !matches!(self.input, Input::Messages) {
            self.transport_mismatch(Transport::WebSocket, &mut events);
        }
        if self.mode != Mode::Decoding {
            self.bypass_message(kind, payload, &mut events);
            return events;
        }
        self.first_byte_at.get_or_insert(now);
        let limits = self.table.limits;
        if payload.len() as u64 > limits.max_frame_bytes {
            let violation = LimitViolation::new(
                LimitKind::FrameBytes,
                limits.max_frame_bytes,
                limits.max_frame_bytes + 1,
            );
            let offset = self.next_offset + limits.max_frame_bytes;
            self.stream_failure(
                StreamFailureKind::LimitExceeded(violation),
                offset,
                &mut events,
            );
            self.bypass_message(kind, payload, &mut events);
            return events;
        }
        self.table.expire(now, &mut events);
        let data = match kind {
            MessageKind::Text | MessageKind::Binary => Some(payload.to_vec()),
            MessageKind::Ping | MessageKind::Pong | MessageKind::Close => None,
        };
        let block = SseEvent {
            start: self.next_offset,
            raw: payload.to_vec(),
            event: None,
            data,
        };
        let frame_at = events.len();
        let undecodable = self.process_block(block, carrier, now, &mut events);
        // A message the decoder could not decode ends the response when the
        // bypass's terminal predicate reads it as the terminal event (only a
        // text or binary message is ever decoded, so only one can be
        // undecodable).
        let undecoded_end = undecodable.and_then(|(frame, cause)| {
            let event_type = websocket_terminal_event(self.table.format, payload)?;
            Some(UndecodedTerminal {
                frame,
                event_type: event_type.to_owned(),
                response_id: self.response_id.clone(),
                cause,
            })
        });
        let ended = kind == MessageKind::Close
            || undecoded_end.is_some()
            || events[frame_at..].iter().any(|event| {
                matches!(
                    event,
                    AssemblyEvent::Lifecycle(LifecycleEvent {
                        kind: LifecycleKind::ResponseCompleted
                            | LifecycleKind::ResponseIncomplete
                            | LifecycleKind::ResponseFailed
                            | LifecycleKind::ProviderError,
                        ..
                    })
                )
            });
        if let Some(end) = undecoded_end {
            events.push(AssemblyEvent::UndecodedTerminal(end));
        }
        if ended {
            let truncated = ItemFailureKind::Truncated {
                detail: "WebSocket response ended before the item completed".to_owned(),
            };
            self.table.fail_all_open(&truncated, None, &mut events);
            self.mode = Mode::Finished;
        }
        events
    }

    /// Pass one message through untouched. A WebSocket response whose
    /// stream failed still ends at a close message or at its terminal event,
    /// so the proxy's [`ItemAssembler::is_finished`] routing gives the next
    /// response on the connection a fresh assembler; every open item already
    /// failed with the stream.
    fn bypass_message(
        &mut self,
        kind: MessageKind,
        payload: &[u8],
        events: &mut Vec<AssemblyEvent>,
    ) {
        let ends = self.mode == Mode::Bypass
            && matches!(self.input, Input::Messages)
            && match kind {
                MessageKind::Close => true,
                MessageKind::Text | MessageKind::Binary => {
                    websocket_terminal_event(self.table.format, payload).is_some()
                }
                MessageKind::Ping | MessageKind::Pong => false,
            };
        self.bypass(payload.to_vec(), FrameCarrier::Message(kind), events);
        if ends {
            self.mode = Mode::Finished;
        }
    }

    /// Input of the `received` transport reached an assembler of another
    /// one: fail every open item and the stream, after passing through
    /// everything already received but not yet framed, so nothing is lost
    /// or reordered.
    fn transport_mismatch(&mut self, received: Transport, events: &mut Vec<AssemblyEvent>) {
        let residual = match &mut self.input {
            Input::Sse(framer) => framer.take_residual(),
            Input::Json { body } => Some(Residual {
                start: 0,
                bytes: std::mem::take(body),
            }),
            Input::Messages => None,
        };
        let kind = StreamFailureKind::TransportMismatch {
            expected: self.table.transport,
            received,
        };
        let offset = residual.as_ref().map_or(self.next_offset, |residual| residual.start);
        self.stream_failure(kind, offset, events);
        if let Some(Residual { start, bytes }) = residual {
            self.emit_raw(start, bytes, FrameKind::Bypass, FrameCarrier::Body, events);
        }
    }

    /// Enforce the buffering-duration limit at `now` without new bytes.
    pub fn poll(&mut self, now: Instant) -> Vec<AssemblyEvent> {
        let mut events = Vec::new();
        self.poll_into(now, &mut events);
        events
    }

    fn poll_into(&mut self, now: Instant, events: &mut Vec<AssemblyEvent>) {
        if self.mode != Mode::Decoding {
            return;
        }
        match self.input {
            Input::Sse(_) | Input::Messages => self.table.expire(now, events),
            Input::Json { .. } => self.check_json_body(now, events),
        }
    }

    /// The response body ended at `now`. Every item still open fails as
    /// truncated; bytes after the last complete SSE event are emitted as a
    /// [`FrameKind::Trailing`] frame.
    pub fn finish(&mut self, now: Instant) -> Vec<AssemblyEvent> {
        let mut events = Vec::new();
        if self.mode == Mode::Decoding {
            match &mut self.input {
                Input::Sse(framer) => {
                    let (blocks, overflow, residual) = framer.finish();
                    self.process_blocks(blocks, now, &mut events);
                    if let Some(overflow) = overflow {
                        self.overflow(overflow, &mut events);
                    } else if let Some(Residual { start, bytes }) = residual {
                        self.table.expire(now, &mut events);
                        self.emit_raw(
                            start,
                            bytes,
                            FrameKind::Trailing,
                            FrameCarrier::Body,
                            &mut events,
                        );
                    } else {
                        self.table.expire(now, &mut events);
                    }
                }
                Input::Json { .. } => {
                    self.check_json_body(now, &mut events);
                    if self.mode == Mode::Decoding {
                        self.decode_json_body(now, &mut events);
                    }
                }
                Input::Messages => self.table.expire(now, &mut events),
            }
        }
        let truncated = ItemFailureKind::Truncated {
            detail: "response body ended before the item completed".to_owned(),
        };
        self.table.fail_all_open(&truncated, None, &mut events);
        self.mode = Mode::Finished;
        events
    }

    /// Abort the response (downstream disconnect or upstream cancellation).
    /// Every open item fails as cancelled; completed items are unaffected.
    /// Bytes already received but not yet framed are emitted as a trailing
    /// frame so nothing received is lost (a WebSocket response has none:
    /// every message is complete when it is pushed).
    pub fn abort(&mut self, cause: AbortCause) -> Vec<AssemblyEvent> {
        let mut events = Vec::new();
        if self.mode == Mode::Decoding {
            let residual = match &mut self.input {
                Input::Sse(framer) => framer.take_residual(),
                // An empty body emits no frame (`emit_raw` skips empty bytes).
                Input::Json { body } => Some(Residual {
                    start: 0,
                    bytes: std::mem::take(body),
                }),
                Input::Messages => None,
            };
            if let Some(Residual { start, bytes }) = residual {
                self.emit_raw(
                    start,
                    bytes,
                    FrameKind::Trailing,
                    FrameCarrier::Body,
                    &mut events,
                );
            }
        }
        self.table
            .fail_all_open(&ItemFailureKind::Cancelled { cause }, None, &mut events);
        self.mode = Mode::Finished;
        events
    }

    fn next_frame_id(&mut self) -> FrameId {
        let id = FrameId(self.next_frame);
        self.next_frame += 1;
        id
    }

    /// Emit raw bytes as one frame that carries nothing. Empty bytes of a
    /// byte stream are no frame; an empty WebSocket message still is one.
    fn emit_raw(
        &mut self,
        start: u64,
        bytes: Vec<u8>,
        kind: FrameKind,
        carrier: FrameCarrier,
        events: &mut Vec<AssemblyEvent>,
    ) {
        if bytes.is_empty() && carrier == FrameCarrier::Body {
            return;
        }
        let id = self.next_frame_id();
        let end = start + bytes.len() as u64;
        self.next_offset = end;
        events.push(AssemblyEvent::Frame(FrameRecord {
            id,
            span: ByteSpan { start, end },
            raw: Arc::from(bytes),
            kind,
            carries: Vec::new(),
            carrier,
        }));
    }

    fn bypass(&mut self, bytes: Vec<u8>, carrier: FrameCarrier, events: &mut Vec<AssemblyEvent>) {
        let start = self.next_offset;
        self.emit_raw(start, bytes, FrameKind::Bypass, carrier, events);
    }

    fn stream_failure(
        &mut self,
        kind: StreamFailureKind,
        offset: u64,
        events: &mut Vec<AssemblyEvent>,
    ) {
        events.push(AssemblyEvent::StreamFailed(StreamFailure {
            kind: kind.clone(),
            offset,
        }));
        self.table.fail_all_open(
            &ItemFailureKind::StreamFailed { failure: kind },
            None,
            events,
        );
        self.mode = Mode::Bypass;
    }

    fn overflow(&mut self, overflow: FrameOverflow, events: &mut Vec<AssemblyEvent>) {
        self.stream_failure(
            StreamFailureKind::LimitExceeded(overflow.violation),
            overflow.offset,
            events,
        );
        if let Input::Sse(framer) = &mut self.input {
            if let Some(Residual { start, bytes }) = framer.take_residual() {
                self.emit_raw(start, bytes, FrameKind::Bypass, FrameCarrier::Body, events);
            }
        }
    }

    fn check_json_body(&mut self, now: Instant, events: &mut Vec<AssemblyEvent>) {
        let Input::Json { body } = &mut self.input else {
            return;
        };
        let limits = self.table.limits;
        let failure = if body.len() as u64 > limits.max_frame_bytes {
            let violation = LimitViolation::new(
                LimitKind::FrameBytes,
                limits.max_frame_bytes,
                limits.max_frame_bytes + 1,
            );
            Some((violation, limits.max_frame_bytes))
        } else {
            let elapsed = self
                .first_byte_at
                .map(|first| now.saturating_duration_since(first))
                .unwrap_or_default();
            (elapsed > limits.max_buffering).then(|| {
                let violation = LimitViolation::new(
                    LimitKind::BufferingDuration,
                    duration_millis(limits.max_buffering),
                    duration_millis(elapsed),
                );
                (violation, body.len() as u64)
            })
        };
        if let Some((violation, offset)) = failure {
            let bytes = std::mem::take(body);
            self.stream_failure(StreamFailureKind::LimitExceeded(violation), offset, events);
            self.emit_raw(0, bytes, FrameKind::Bypass, FrameCarrier::Body, events);
        }
    }

    fn process_blocks(
        &mut self,
        blocks: Vec<SseEvent>,
        now: Instant,
        events: &mut Vec<AssemblyEvent>,
    ) {
        for block in blocks {
            self.table.expire(now, events);
            self.process_block(block, FrameCarrier::Body, now, events);
        }
    }

    /// Decode one SSE event block, or one WebSocket message presented as a
    /// block whose `data` is the whole payload (`None` for a control
    /// message). Returns the frame and the cause when the payload was
    /// undecodable.
    fn process_block(
        &mut self,
        block: SseEvent,
        carrier: FrameCarrier,
        now: Instant,
        events: &mut Vec<AssemblyEvent>,
    ) -> Option<(FrameId, UndecodableCause)> {
        let id = self.next_frame_id();
        let span = ByteSpan {
            start: block.start,
            end: block.start + block.raw.len() as u64,
        };
        self.next_offset = span.end;
        let limits = self.table.limits;
        let mut cx = FrameCx {
            table: &mut self.table,
            frame: id,
            frame_bytes: span.len(),
            document: None,
            now,
            response_id: self.response_id.take(),
            carries: Vec::new(),
            charged: HashSet::new(),
            events: Vec::new(),
        };
        let mut undecodable = None;
        let kind = match block.data.as_deref() {
            None if carrier == FrameCarrier::Body => FrameKind::Comment,
            None => FrameKind::Control,
            Some(b"[DONE]") => {
                cx.lifecycle(LifecycleKind::DoneSentinel, None);
                FrameKind::DoneSentinel
            }
            Some(data) => match decode_payload(data, &limits) {
                Ok((text, value)) => {
                    self.decoder.decode_event(&mut cx, block.event.as_deref(), &value, text)
                }
                Err(cause) => {
                    let failure = match &cause {
                        UndecodableCause::Limit(violation) => {
                            ItemFailureKind::LimitExceeded(*violation)
                        }
                        UndecodableCause::Malformed { reason } => {
                            ItemFailureKind::UndecodableFrame {
                                frame: id,
                                reason: reason.clone(),
                            }
                        }
                    };
                    cx.fail_all_open(&failure);
                    let reason = cause.to_string();
                    undecodable = Some((id, cause));
                    FrameKind::Undecodable { reason }
                }
            },
        };
        let FrameCx {
            carries,
            events: caused,
            response_id,
            ..
        } = cx;
        self.response_id = response_id;
        events.push(AssemblyEvent::Frame(FrameRecord {
            id,
            span,
            raw: Arc::from(block.raw),
            kind,
            carries,
            carrier,
        }));
        events.extend(caused);
        undecodable
    }

    fn decode_json_body(&mut self, now: Instant, events: &mut Vec<AssemblyEvent>) {
        let Input::Json { body } = &mut self.input else {
            return;
        };
        let body = std::mem::take(body);
        if body.is_empty() {
            return;
        }
        let id = self.next_frame_id();
        let span = ByteSpan {
            start: 0,
            end: body.len() as u64,
        };
        self.next_offset = span.end;
        let limits = self.table.limits;
        let decoded = decode_payload(&body, &limits);
        let mut cx = FrameCx {
            table: &mut self.table,
            frame: id,
            frame_bytes: 0,
            document: None,
            now,
            response_id: None,
            carries: Vec::new(),
            charged: HashSet::new(),
            events: Vec::new(),
        };
        let kind = match &decoded {
            Ok((text, value)) => {
                cx.document = Some(text);
                self.decoder.decode_body(&mut cx, value, text);
                FrameKind::JsonBody
            }
            Err(cause) => FrameKind::Undecodable {
                reason: cause.to_string(),
            },
        };
        let FrameCx {
            carries,
            events: caused,
            ..
        } = cx;
        events.push(AssemblyEvent::Frame(FrameRecord {
            id,
            span,
            raw: Arc::from(body.as_slice()),
            kind,
            carries,
            carrier: FrameCarrier::Body,
        }));
        events.extend(caused);
        // A body over the JSON shape limits is never parsed, so none of its
        // items can be assembled: report it as a typed stream failure.
        if let Err(UndecodableCause::Limit(violation)) = decoded {
            events.push(AssemblyEvent::StreamFailed(StreamFailure {
                kind: StreamFailureKind::LimitExceeded(violation),
                offset: 0,
            }));
        }
    }
}

fn malformed(error: impl std::fmt::Display) -> UndecodableCause {
    UndecodableCause::Malformed {
        reason: error.to_string(),
    }
}

/// The decoder's judgement of one payload: within the JSON shape limits
/// (every byte later parsed is metered here), UTF-8, and one plain JSON
/// document ([`plain_json`]: no key changes how the bytes are read, so no
/// second document is parsed past the meter).
fn decode_payload<'a>(
    data: &'a [u8],
    limits: &AssemblyLimits,
) -> Result<(&'a str, Value), UndecodableCause> {
    meter_document(data, limits).map_err(UndecodableCause::Limit)?;
    let text = std::str::from_utf8(data).map_err(malformed)?;
    let value = plain_json::from_str(text).map_err(malformed)?;
    Ok((text, value))
}
