// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The incremental model of one session's LLM traffic
//! (`specs/LLM-Traffic-Visualizer.md` § "Assembly").
//!
//! [`TrafficView`] consumes session events in order, each with its cursor (its
//! 1-based position in the session's merged event list), and keeps:
//!
//! - every exchange's chunks, joined by index, with missing chunks reported;
//! - the link from an exchange to its `LlmRequest` (by `exchangeId`), and an
//!   exchange of its own for an `LlmRequest` without captured traffic;
//! - the parsed form of each exchange, computed when it changes and cached;
//! - the threads and lanes ([`crate::threads`]).
//!
//! Every body and header value is redacted with
//! [`ah_credentials::traffic_redaction`] as it is derived, so nothing this
//! type returns can carry a credential that a recording written before a
//! detector existed still holds. The proxy and the recorder redacted it
//! already; this is the serve-time pass of the spec's § "Redaction".

use std::collections::HashMap;

use ah_credentials::traffic_redaction::{
    TrafficRedactor, is_sensitive_header_name, redaction_marker,
};
use ah_rest_api_contract::llm_traffic_chunks::{LlmTrafficExchangeChunks, LlmTrafficPartChunks};
use ah_rest_api_contract::llm_traffic_sources::{
    ProxyRequestRecord, RelayTunnelRecord, TrafficSourceEvent, is_valid_capture_session_id,
};
use ah_rest_api_contract::{SessionEvent, SessionLlmRequestEvent};

use crate::filter::TrafficFilter;
use crate::model::{
    ApiKind, BlockKind, BodiesState, CapNotice, Conversation, CostLine, ExchangeCost,
    ExchangeDetail, ExchangeOrigin, ExchangeState, ExchangeSummary, PartView, PromptDelta,
    TimingPrecision, TrafficAvailability, TrafficLinks, TrafficList, TrafficThread, TrafficUpdate,
    TunnelSummary, Usage,
};
use crate::parse::{self, RequestFacts};
use crate::sources::SourceTally;
use crate::threads::{self, ThreadInput, ThreadKey};

/// Longest preview, in characters.
pub const PREVIEW_CHARS: usize = 200;

/// What is derived from an exchange's raw parts, recomputed when they change.
#[derive(Debug, Clone, Default)]
struct Derived {
    detail: ExchangeDetail,
    thread: ThreadInput,
    /// The request's prompt, hashed per part, for the prompt delta.
    prompt: Option<PromptPrint>,
}

/// A request's prompt, hashed: the system prompt, the tools and each message,
/// so the delta against the previous request of the thread is a comparison of
/// hashes, not of bodies.
#[derive(Debug, Clone, Default, PartialEq)]
struct PromptPrint {
    system: u64,
    tools: u64,
    /// Each message's hash and role.
    messages: Vec<(u64, String)>,
}

impl PromptPrint {
    fn of(conversation: &Conversation) -> Option<Self> {
        if conversation.parse_error.is_some() {
            return None;
        }
        let hash = |value: &dyn erased::Json| threads::stable_hash(&value.json());
        Some(Self {
            system: hash(&conversation.system),
            tools: hash(&conversation.tools),
            messages: conversation
                .messages
                .iter()
                .map(|message| (hash(&message.blocks), message.role.clone()))
                .collect(),
        })
    }
}

mod erased {
    /// A value hashed by its JSON form.
    pub trait Json {
        fn json(&self) -> Vec<u8>;
    }
    impl<T: serde::Serialize> Json for T {
        fn json(&self) -> Vec<u8> {
            serde_json::to_vec(self).unwrap_or_default()
        }
    }
}

/// What `current` added to the prompt since `previous` (the previous request
/// of its thread, `previous_id`).
fn prompt_delta(previous_id: &str, previous: &PromptPrint, current: &PromptPrint) -> PromptDelta {
    let common = previous
        .messages
        .iter()
        .zip(&current.messages)
        .take_while(|(a, b)| a == b)
        .count();
    let mut changed = Vec::new();
    if previous.system != current.system {
        changed.push("system".to_string());
    }
    if previous.tools != current.tools {
        changed.push("tools".to_string());
    }
    let grown = common == previous.messages.len();
    if !grown {
        changed.push("messages".to_string());
    }
    // A grown history starts with the echo of the previous response (an
    // assistant message), which the previous exchange already shows.
    let mut added_from = common;
    if grown
        && current.messages.get(added_from).is_some_and(|(_, role)| role == "assistant")
        && current.messages.len() > added_from + 1
    {
        added_from += 1;
    }
    PromptDelta {
        previous_id: previous_id.to_string(),
        added_from_message: added_from as u32,
        changed_prefix: !changed.is_empty(),
        changed,
        removed_messages: (previous.messages.len() - common) as u32,
    }
}

/// The API-equivalent cost of an exchange's usage, from the built-in price
/// table (`ah_llm_cost`), with its split by token category. Anthropic
/// reports its input without the cached part; the other APIs include it.
fn cost_usd(
    api: ApiKind,
    model: Option<&str>,
    usage: &Usage,
    started_at_ms: Option<u64>,
) -> Option<(f64, ExchangeCost)> {
    let model = model?;
    if usage.is_empty() {
        return None;
    }
    let input = usage.input_tokens.unwrap_or(0);
    let cache_read = usage.cache_read_tokens.unwrap_or(0);
    let cache_write = usage.cache_write_tokens.unwrap_or(0);
    let exclusive = api == ApiKind::AnthropicMessages || usage.cache_write_tokens.is_some();
    let tokens = ah_llm_cost::UsageBreakdown {
        uncached_input: if exclusive {
            input
        } else {
            input.saturating_sub(cache_read)
        },
        cache_read,
        cache_write_5m: if exclusive { cache_write } else { 0 },
        cache_write_default: if exclusive { 0 } else { cache_write },
        output: usage.output_tokens.unwrap_or(0),
        ..Default::default()
    };
    let day = started_at_ms
        .and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64))
        .map(|time| time.date_naive());
    let table = ah_llm_cost::PriceTable::builtin_shared()?;
    let (rates, cost) = table.cost(model, &tokens, day)?;
    Some((cost.total(), exchange_cost(&tokens, &rates, &cost)))
}

/// The cost by category, for the RAW LLM view's stacked prompt bar and its
/// Cost section (LTV-AREQ10).
fn exchange_cost(
    tokens: &ah_llm_cost::UsageBreakdown,
    rates: &ah_llm_cost::ResolvedRates,
    cost: &ah_llm_cost::CostBreakdown,
) -> ExchangeCost {
    let line = |tokens: u64, usd: f64, rate: f64| CostLine {
        tokens,
        usd_per_mtok: rate,
        usd,
    };
    let written = tokens.cache_write_5m + tokens.cache_write_1h + tokens.cache_write_default;
    let written_usd = cost.cache_write_5m + cost.cache_write_1h + cost.cache_write_default;
    let written_rate = if written > 0 {
        written_usd * 1_000_000.0 / written as f64
    } else if rates.cache_write_5m > 0.0 {
        rates.cache_write_5m
    } else {
        rates.cache_write_default
    };
    let prompt = tokens.uncached_input + tokens.cache_read + written;
    ExchangeCost {
        uncached_input: line(tokens.uncached_input, cost.uncached_input, rates.input),
        cache_read: line(tokens.cache_read, cost.cache_read, rates.cache_read),
        cache_write: line(written, written_usd, written_rate),
        output: line(tokens.output, cost.output, rates.output),
        without_cache_usd: prompt as f64 * rates.input / 1_000_000.0 + cost.output,
    }
}

#[derive(Debug, Clone, Default)]
struct Entry {
    id: String,
    seq: u32,
    cursor: u64,
    first_ts: u64,
    last_ts: u64,
    /// The exchange's chunks, joined by the shared reassembly
    /// ([`ah_rest_api_contract::llm_traffic_chunks`]).
    chunks: LlmTrafficExchangeChunks,
    llm: Option<SessionLlmRequestEvent>,
    /// A remote proxy's record of the exchange: its capture session and line
    /// (`specs/LLM-Traffic-Sources.md` § "The view").
    proxy: Option<(String, ProxyRequestRecord)>,
    derived: Option<Derived>,
}

/// One session's LLM traffic, built incrementally from its events.
#[derive(Debug, Clone, Default)]
pub struct TrafficView {
    entries: Vec<Entry>,
    by_id: HashMap<String, usize>,
    cap: Option<CapNotice>,
    captured: bool,
    redactor: TrafficRedactor,
    threads: Vec<TrafficThread>,
    /// The thread id of each entry, by entry index.
    thread_ids: Vec<String>,
    /// The prompt delta of each entry against the previous request of its
    /// thread, by entry index.
    deltas: Vec<Option<PromptDelta>>,
    /// What every traffic source held.
    tally: SourceTally,
    /// The relay's tunnel records, by their sequence number.
    tunnels: std::collections::BTreeMap<(String, u64), RelayTunnelRecord>,
    /// Set when the caller knows the session ended (its history holds a
    /// terminal status), so a silent source is `unreachable`, not `pending`.
    session_ended: bool,
}

/// A recording timestamp in milliseconds. AHR event timestamps are Unix
/// seconds; a value that is already milliseconds is kept (some paths stamp
/// milliseconds).
fn timestamp_ms(timestamp: u64) -> u64 {
    if timestamp > 100_000_000_000 {
        timestamp
    } else {
        timestamp.saturating_mul(1000)
    }
}

fn utf8(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn truncate_chars(text: &str, limit: usize) -> String {
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match collapsed.char_indices().nth(limit) {
        Some((cut, _)) => format!("{}…", &collapsed[..cut]),
        None => collapsed,
    }
}

impl TrafficView {
    /// An empty view.
    pub fn new() -> Self {
        Self::default()
    }

    /// A view of `events`, each with its cursor.
    pub fn from_events<'a>(events: impl IntoIterator<Item = (u64, &'a SessionEvent)>) -> Self {
        let mut view = Self::new();
        for (cursor, event) in events {
            for index in view.apply(cursor, event) {
                view.entries[index].derived = None;
            }
        }
        view.refresh_threads();
        view
    }

    /// A view of a whole event list, cursors counted from 1.
    pub fn from_event_list(events: &[SessionEvent]) -> Self {
        Self::from_events(events.iter().enumerate().map(|(index, event)| (index as u64 + 1, event)))
    }

    /// Whether the session captured traffic bodies, not only metadata.
    pub fn captured(&self) -> bool {
        self.captured
    }

    /// The cap notice, when the capture stopped at its cap.
    pub fn cap_reached(&self) -> Option<&CapNotice> {
        self.cap.as_ref()
    }

    /// The threads, with their lanes.
    pub fn threads(&self) -> &[TrafficThread] {
        &self.threads
    }

    /// How many exchanges the view holds.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the view holds no exchange.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn entry_for(&mut self, id: &str, cursor: u64, timestamp: u64) -> usize {
        if let Some(index) = self.by_id.get(id) {
            let entry = &mut self.entries[*index];
            entry.last_ts = entry.last_ts.max(timestamp);
            return *index;
        }
        let index = self.entries.len();
        self.entries.push(Entry {
            id: id.to_string(),
            seq: index as u32 + 1,
            cursor,
            first_ts: timestamp,
            last_ts: timestamp,
            ..Entry::default()
        });
        self.thread_ids.push(String::new());
        self.by_id.insert(id.to_string(), index);
        index
    }

    /// Apply one event; the indices of the entries it changed.
    fn apply(&mut self, cursor: u64, event: &SessionEvent) -> Vec<usize> {
        self.tally.observe(event);
        match event {
            SessionEvent::LlmTraffic(chunk) => {
                self.captured = true;
                let id = utf8(&chunk.exchange_id);
                let index = self.entry_for(&id, cursor, chunk.timestamp);
                if !self.entries[index].chunks.push(chunk) {
                    return Vec::new();
                }
                vec![index]
            }
            SessionEvent::LlmRequest(request) => {
                let id = request
                    .capture
                    .as_ref()
                    .and_then(|capture| capture.exchange_id.as_ref())
                    .map(|id| utf8(id))
                    // A stable id for a metadata-only call: the hash of the event
                    // itself, so a bookmark or a live row names the same call
                    // however the history is merged or replayed.
                    .unwrap_or_else(|| {
                        let json = serde_json::to_vec(request).unwrap_or_default();
                        format!("llm-{:016x}", threads::stable_hash(&json))
                    });
                let index = self.entry_for(&id, cursor, request.timestamp);
                self.entries[index].llm = Some(request.clone());
                vec![index]
            }
            SessionEvent::LlmTrafficCapReached(notice) => {
                self.cap.get_or_insert_with(|| CapNotice {
                    captured_bytes: notice.captured_bytes,
                    max_bytes: notice.max_bytes,
                    dropped_exchange_id: utf8(&notice.dropped_exchange_id),
                });
                Vec::new()
            }
            SessionEvent::Orchestration(orchestration) => {
                match TrafficSourceEvent::from_event(event) {
                    // The id becomes part of exchange ids and URLs, so only a
                    // well-formed one is taken.
                    Some(TrafficSourceEvent::ProxyRequests(batch))
                        if is_valid_capture_session_id(&batch.capture_session_id) =>
                    {
                        let mut changed = Vec::new();
                        for record in batch.records {
                            // Stable however the events are merged or replayed;
                            // a record delivered twice is one exchange.
                            let id = format!("proxy-{}-{}", batch.capture_session_id, record.seq);
                            if self.by_id.contains_key(&id) {
                                continue;
                            }
                            let index = self.entry_for(&id, cursor, orchestration.timestamp);
                            self.entries[index].proxy =
                                Some((batch.capture_session_id.clone(), record));
                            changed.push(index);
                        }
                        changed
                    }
                    Some(TrafficSourceEvent::RelayTunnels(batch)) => {
                        // `seq` restarts at 1 in each relay launch.
                        for record in batch.records {
                            self.tunnels
                                .entry((batch.capture_session_id.clone(), record.seq))
                                .or_insert(record);
                        }
                        Vec::new()
                    }
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    /// Apply one live event and return the updates a client needs: the
    /// changed exchange, the thread list when it changed, and the cap notice
    /// the first time it appears.
    pub fn push(&mut self, cursor: u64, event: &SessionEvent) -> Vec<TrafficUpdate> {
        let had_cap = self.cap.is_some();
        let changed = self.apply(cursor, event);
        let mut updates = Vec::new();
        if !changed.is_empty() {
            for index in &changed {
                self.entries[*index].derived = None;
            }
            let before = self.threads.clone();
            let before_ids = self.thread_ids.clone();
            self.refresh_threads();
            // An exchange whose thread changed (a `previous_response_id`
            // resolved later) is resent too.
            let moved: Vec<usize> = (0..self.thread_ids.len())
                .filter(|other| {
                    !changed.contains(other)
                        && before_ids.get(*other).is_some_and(|old| *old != self.thread_ids[*other])
                })
                .collect();
            for other in moved {
                updates.push(TrafficUpdate::Exchange(Box::new(self.summary_at(other))));
            }
            for index in changed {
                updates.push(TrafficUpdate::Exchange(Box::new(self.summary_at(index))));
            }
            if self.threads != before {
                updates.push(TrafficUpdate::Threads(self.threads.clone()));
            }
        }
        if !had_cap {
            if let Some(cap) = &self.cap {
                updates.push(TrafficUpdate::CapReached(cap.clone()));
            }
        }
        updates
    }

    fn derived(&mut self, index: usize) -> &Derived {
        if self.entries[index].derived.is_none() {
            let derived = derive(&self.redactor, &self.entries[index]);
            self.entries[index].derived = Some(derived);
        }
        self.entries[index].derived.as_ref().expect("derived just now")
    }

    fn refresh_threads(&mut self) {
        let inputs: Vec<ThreadInput> = (0..self.entries.len())
            .map(|index| self.derived(index).thread.clone())
            .collect();
        let (threads, ids) = threads::compute(&inputs);
        self.threads = threads;
        self.thread_ids = ids;
        self.refresh_deltas();
    }

    /// Each entry's prompt delta against the previous request of its thread
    /// (in time order).
    fn refresh_deltas(&mut self) {
        let mut deltas = vec![None; self.entries.len()];
        let mut last: HashMap<String, usize> = HashMap::new();
        for index in self.time_order() {
            let thread = self.thread_ids[index].clone();
            let Some(current) = self.derived(index).prompt.clone() else {
                continue;
            };
            if let Some(&previous) = last.get(&thread) {
                if let Some(print) =
                    &self.entries[previous].derived.as_ref().and_then(|d| d.prompt.as_ref())
                {
                    deltas[index] = Some(prompt_delta(&self.entries[previous].id, print, &current));
                }
            }
            last.insert(thread, index);
        }
        self.deltas = deltas;
    }

    fn summary_at(&mut self, index: usize) -> ExchangeSummary {
        let thread_id = self.thread_ids[index].clone();
        let delta = self.deltas.get(index).cloned().flatten();
        let mut summary = self.derived(index).detail.summary.clone();
        summary.thread_id = thread_id;
        summary.prompt_delta = delta;
        summary
    }

    fn detail_at(&mut self, index: usize) -> ExchangeDetail {
        let thread_id = self.thread_ids[index].clone();
        let delta = self.deltas.get(index).cloned().flatten();
        let mut detail = self.derived(index).detail.clone();
        detail.summary.thread_id = thread_id;
        detail.summary.prompt_delta = delta;
        detail
    }

    /// Entry indices in time order: by start, then by order of appearance.
    fn time_order(&mut self) -> Vec<usize> {
        let mut order: Vec<(u64, u32, usize)> = (0..self.entries.len())
            .map(|index| {
                let summary = &self.derived(index).detail.summary;
                (summary.started_at_ms.unwrap_or(0), summary.seq, index)
            })
            .collect();
        order.sort_unstable();
        order.into_iter().map(|(_, _, index)| index).collect()
    }

    /// Every exchange's summary, in time order.
    pub fn summaries(&mut self) -> Vec<ExchangeSummary> {
        self.time_order().into_iter().map(|index| self.summary_at(index)).collect()
    }

    /// The exchanges that pass `filter`, in time order.
    pub fn filtered(&mut self, filter: &TrafficFilter) -> Vec<ExchangeSummary> {
        let mut out = Vec::new();
        for index in self.time_order() {
            // Only a search reads the bodies, and only then is the detail
            // (bodies included) needed.
            let summary = self.summary_at(index);
            let wants_detail =
                filter.q.as_deref().is_some_and(|q| !q.trim().is_empty()) || filter.tool.is_some();
            let detail = wants_detail.then(|| self.detail_at(index));
            if filter.matches(&summary, &self.threads, detail.as_ref()) {
                out.push(summary);
            }
        }
        out
    }

    /// The list response for `filter`.
    pub fn list(
        &mut self,
        session_id: &str,
        filter: &TrafficFilter,
        links: TrafficLinks,
    ) -> TrafficList {
        TrafficList {
            session_id: session_id.to_string(),
            captured: self.captured,
            cap_reached: self.cap.clone(),
            exchanges: self.filtered(filter),
            threads: self.threads.clone(),
            links,
            availability: self.availability(),
            tunnels: self.tunnels(),
        }
    }

    /// Tell the view whether the session has ended (its history holds a
    /// terminal status), so a remote source that never reported is
    /// `unreachable` rather than `pending` ([`SourceTally::report`]).
    pub fn set_session_ended(&mut self, ended: bool) {
        self.session_ended = ended;
    }

    /// What every source of the session's traffic held.
    pub fn availability(&self) -> TrafficAvailability {
        self.tally.report(self.session_ended, &self.redactor)
    }

    /// The relay's tunnel records, redacted, in order.
    pub fn tunnels(&self) -> Vec<TunnelSummary> {
        let mut out: Vec<TunnelSummary> = self
            .tunnels
            .values()
            .map(|record| tunnel_summary(&self.redactor, record))
            .collect();
        // In time order across launches; within one, in the relay's order.
        out.sort_by_key(|tunnel| tunnel.at_ms.unwrap_or(0));
        out
    }

    /// One exchange's detail.
    pub fn detail(&mut self, id: &str) -> Option<ExchangeDetail> {
        let index = *self.by_id.get(id)?;
        Some(self.detail_at(index))
    }

    /// Every exchange's detail that passes `filter`, in time order (exports).
    pub fn details(&mut self, filter: &TrafficFilter) -> Vec<ExchangeDetail> {
        let mut out = Vec::new();
        for index in self.time_order() {
            let detail = self.detail_at(index);
            if filter.matches(&detail.summary, &self.threads, Some(&detail)) {
                out.push(detail);
            }
        }
        out
    }
}

/// Redact a request target: the value of every query parameter whose name
/// marks credential material ([`is_sensitive_header_name`]: `key`, `token`,
/// …) is replaced whole, and the rest goes through the text detectors.
fn redact_path(redactor: &TrafficRedactor, path: &str, redactions: &mut u32) -> String {
    let (route, query) = match path.split_once('?') {
        Some((route, query)) => (route, Some(query)),
        None => (path, None),
    };
    let mut out = String::with_capacity(path.len());
    let redacted = redactor.redact_text(route);
    *redactions += redacted.redactions as u32;
    out.push_str(&redacted.text);
    if let Some(query) = query {
        out.push('?');
        let pairs: Vec<String> = query
            .split('&')
            .map(|pair| match pair.split_once('=') {
                Some((name, value)) if is_sensitive_header_name(name) && !value.is_empty() => {
                    *redactions += 1;
                    format!(
                        "{name}={}",
                        redaction_marker(
                            ah_credentials::traffic_redaction::SENSITIVE_HEADER_DETECTOR
                        )
                    )
                }
                _ => {
                    let redacted = redactor.redact_text(pair);
                    *redactions += redacted.redactions as u32;
                    redacted.text
                }
            })
            .collect();
        out.push_str(&pairs.join("&"));
    }
    out
}

/// Redact one stored part: its headers (a credential-bearing name loses its
/// whole value, whatever the stored value looks like) and its body.
fn part_view(
    redactor: &TrafficRedactor,
    part: &LlmTrafficPartChunks,
    redactions: &mut u32,
) -> PartView {
    let head = part.head().cloned().unwrap_or_default();
    let headers = head
        .headers
        .iter()
        .map(|(name, value)| {
            if is_sensitive_header_name(name) {
                let marker =
                    redaction_marker(ah_credentials::traffic_redaction::SENSITIVE_HEADER_DETECTOR);
                // A value that is already a marker was redacted upstream and
                // is not counted again.
                if !value.starts_with("[REDACTED") {
                    *redactions += 1;
                }
                (name.clone(), marker)
            } else {
                let redacted = redactor.redact_text(value);
                *redactions += redacted.redactions as u32;
                (name.clone(), redacted.text)
            }
        })
        .collect();
    let redacted = redactor.redact_body(&part.body());
    *redactions += redacted.redactions as u32;
    PartView {
        headers,
        body: redacted.text,
        body_omitted: head.body_omitted,
        incomplete: head.incomplete,
        missing_chunks: part.missing_chunks(),
    }
}

/// Texts in a tool call's input that a launched sub-agent's first message can
/// equal (`Task`/`Agent` tools take the sub-agent's prompt).
fn launch_texts(input: &str) -> Vec<String> {
    let Ok(serde_json::Value::Object(object)) = serde_json::from_str::<serde_json::Value>(input)
    else {
        return Vec::new();
    };
    ["prompt", "description", "task", "message", "instructions"]
        .iter()
        .filter_map(|key| object.get(*key).and_then(serde_json::Value::as_str))
        .map(threads::normalize_text)
        .filter(|text| !text.is_empty())
        .collect()
}

/// Unix milliseconds of an RFC 3339 time.
fn rfc3339_ms(time: &str) -> Option<u64> {
    chrono::DateTime::parse_from_rfc3339(time)
        .ok()
        .and_then(|time| u64::try_from(time.timestamp_millis()).ok())
}

/// Text from a remote source, redacted (`specs/LLM-Traffic-Sources.md`
/// § "Redaction").
fn redacted(redactor: &TrafficRedactor, text: &str, redactions: &mut u32) -> String {
    let result = redactor.redact_text(text);
    *redactions += result.redactions as u32;
    result.text
}

/// A tunnel record as the surfaces show it: every text field redacted.
fn tunnel_summary(redactor: &TrafficRedactor, record: &RelayTunnelRecord) -> TunnelSummary {
    let mut ignored = 0;
    let mut text = |value: &str| redacted(redactor, value, &mut ignored);
    TunnelSummary {
        seq: record.seq,
        at_ms: rfc3339_ms(&record.time),
        method: text(&record.method),
        target: text(&record.target),
        route: text(&record.route),
        refused: record.outcome != "tunnelled" || record.status != 200,
        status: record.status,
        code: record.code.as_deref().map(&mut text),
        cause: record.cause.as_deref().map(&mut text),
        detail: record.detail.as_deref().map(&mut text),
    }
}

/// An exchange known only from the remote proxy's log: metadata, no bodies.
/// The path decides whether it was an inference call, since the proxy's line
/// says nothing else about it.
fn derive_proxy(redactor: &TrafficRedactor, entry: &Entry, record: &ProxyRequestRecord) -> Derived {
    let mut redactions = 0_u32;
    // The proxy logs paths without their query; one that kept a query (an
    // older line) is redacted like any request target.
    let path = redact_path(redactor, &record.path, &mut redactions);
    let host = redacted(redactor, &record.host, &mut redactions);
    let account =
        (!record.account.is_empty()).then(|| redacted(redactor, &record.account, &mut redactions));
    let api = parse::detect_api(&path, None);
    let inference = api != ApiKind::Other;
    let method = redacted(redactor, &record.method, &mut redactions);
    let ended_at_ms = rfc3339_ms(&record.at).or(Some(timestamp_ms(entry.first_ts)));
    let started_at_ms = ended_at_ms.map(|ended| ended.saturating_sub(record.latency_ms));
    let status = (record.status != 0).then_some(record.status);
    let summary = ExchangeSummary {
        id: entry.id.clone(),
        seq: entry.seq,
        event_cursor: entry.cursor,
        started_at_ms,
        responded_at_ms: None,
        ended_at_ms,
        duration_ms: Some(record.latency_ms),
        timing_precision: TimingPrecision::Ms,
        transport: "http".to_string(),
        preview: format!("Logged by the remote LLM proxy (no bodies): {method}"),
        method,
        route: format!("{host}{path}"),
        host,
        path,
        status,
        state: if status.is_some_and(|status| status >= 400) {
            ExchangeState::Error
        } else {
            ExchangeState::Complete
        },
        inference,
        api,
        model: None,
        stream: false,
        usage: Usage::default(),
        account,
        thread_id: String::new(),
        message_count: 0,
        tool_calls: Vec::new(),
        tool_results: 0,
        stop_reason: None,
        request_bytes: record.request_bytes,
        response_bytes: record.response_bytes,
        redactions,
        bodies: BodiesState::Absent,
        origin: ExchangeOrigin::RemoteProxy,
        prompt_delta: None,
        cost_usd: None,
        cost_breakdown: None,
    };
    let thread = ThreadInput {
        id: entry.id.clone(),
        seq: entry.seq,
        start_ms: started_at_ms.unwrap_or(0),
        end_ms: ended_at_ms.unwrap_or(0),
        // No body, so no conversation key: inference calls join the
        // session's own thread, the rest the `other` one.
        key: if inference {
            ThreadKey::SessionTied
        } else {
            ThreadKey::Other
        },
        ..ThreadInput::default()
    };
    Derived {
        detail: ExchangeDetail {
            summary,
            ..ExchangeDetail::default()
        },
        thread,
        prompt: None,
    }
}

fn derive(redactor: &TrafficRedactor, entry: &Entry) -> Derived {
    if let Some((_, record)) = &entry.proxy {
        if entry.llm.is_none()
            && entry.chunks.request().is_none()
            && entry.chunks.response().is_none()
        {
            return derive_proxy(redactor, entry, record);
        }
    }
    let mut redactions = 0_u32;
    let request_head = entry.chunks.request().and_then(|part| part.head().cloned());
    let response_head = entry.chunks.response().and_then(|part| part.head().cloned());
    let any_head = request_head.as_ref().or(response_head.as_ref());
    let upstream_redactions = request_head.as_ref().map_or(0, |head| head.redactions)
        + response_head.as_ref().map_or(0, |head| head.redactions);

    let request = entry.chunks.request().map(|part| part_view(redactor, part, &mut redactions));
    let response = entry.chunks.response().map(|part| part_view(redactor, part, &mut redactions));

    // The request target can carry a credential in its query string (a
    // Gemini `?key=`), so it is redacted like a header value.
    let path = redact_path(
        redactor,
        &any_head.map(|head| head.path.clone()).unwrap_or_default(),
        &mut redactions,
    );
    let request_json = request
        .as_ref()
        .and_then(|part| serde_json::from_str::<serde_json::Value>(&part.body).ok());
    let mut api = parse::detect_api(&path, request_json.as_ref());
    let inference =
        any_head.map_or(entry.llm.is_some(), |head| head.inference) || entry.llm.is_some();
    if !inference && api != ApiKind::Other && request_json.is_none() {
        api = ApiKind::Other;
    }

    let (conversation, facts) = match &request {
        Some(part) if !part.body_omitted && !part.body.is_empty() => {
            let (conversation, facts) = parse::parse_request(api, &path, &part.body);
            (Some(conversation), facts)
        }
        _ => (None, RequestFacts::default()),
    };
    let response_content = response
        .as_ref()
        .filter(|part| !part.body_omitted)
        .map(|part| parse::parse_response(api, &part.body));

    let status = response_head
        .as_ref()
        .and_then(|head| head.status)
        .filter(|status| *status != 0);
    let missing = request.as_ref().is_some_and(|part| !part.missing_chunks.is_empty())
        || response.as_ref().is_some_and(|part| !part.missing_chunks.is_empty());
    let state = if missing {
        ExchangeState::Partial
    } else if status.is_some_and(|status| status >= 400)
        || response_content.as_ref().is_some_and(|content| content.error.is_some())
    {
        ExchangeState::Error
    } else if response.as_ref().is_some_and(|part| part.incomplete)
        || (entry.chunks.request().is_some() && entry.chunks.response().is_none())
    {
        ExchangeState::Incomplete
    } else {
        ExchangeState::Complete
    };

    let bodies = if entry.chunks.request().is_none() && entry.chunks.response().is_none() {
        BodiesState::Absent
    } else if request.as_ref().is_some_and(|part| part.body_omitted)
        || response.as_ref().is_some_and(|part| part.body_omitted)
    {
        BodiesState::Omitted
    } else {
        BodiesState::Captured
    };

    // Times: the head's milliseconds when the capture recorded them, else
    // the whole-second event timestamps.
    let head_started = request_head
        .as_ref()
        .and_then(|head| head.started_at_ms)
        .or_else(|| response_head.as_ref().and_then(|head| head.started_at_ms));
    let (started_at_ms, responded_at_ms, ended_at_ms, precision) = match head_started {
        Some(started) => (
            Some(started),
            response_head.as_ref().and_then(|head| head.responded_at_ms),
            response_head
                .as_ref()
                .and_then(|head| head.ended_at_ms)
                .or_else(|| request_head.as_ref().and_then(|head| head.ended_at_ms)),
            TimingPrecision::Ms,
        ),
        None => {
            let started = timestamp_ms(entry.first_ts);
            let ended = (entry.chunks.response().is_some() || entry.chunks.request().is_some())
                .then(|| timestamp_ms(entry.last_ts));
            (Some(started), None, ended, TimingPrecision::S)
        }
    };

    let mut usage = response_content.as_ref().map(|content| content.usage).unwrap_or_default();
    if let Some(llm_usage) = entry.llm.as_ref().and_then(|llm| llm.usage.as_ref()) {
        let from_request = Usage {
            input_tokens: llm_usage.input_tokens,
            output_tokens: llm_usage.output_tokens,
            cache_read_tokens: llm_usage.cache_read_input_tokens.or(llm_usage.input_cached_tokens),
            cache_write_tokens: llm_usage
                .cache_creation_input_tokens
                .or(llm_usage.cache_write_tokens),
            reasoning_tokens: llm_usage
                .output_reasoning_tokens
                .or(llm_usage.output_thoughts_tokens),
        };
        if !from_request.is_empty() {
            usage = from_request;
        }
    }

    let tool_calls = response_content.as_ref().map(parse::tool_calls).unwrap_or_default();
    let llm_model =
        entry.llm.as_ref().map(|llm| utf8(&llm.model)).filter(|model| !model.is_empty());
    let model = facts
        .model
        .clone()
        .or_else(|| response_content.as_ref().and_then(|content| content.model.clone()))
        .or(llm_model);

    let response_text = response_content
        .as_ref()
        .map(|content| parse::blocks_text(&content.blocks))
        .unwrap_or_default();
    let preview_source = if !response_text.trim().is_empty() {
        response_text
    } else if !tool_calls.is_empty() {
        format!(
            "→ {}",
            tool_calls.iter().map(|call| call.name.as_str()).collect::<Vec<_>>().join(", ")
        )
    } else if !facts.last_user_text.trim().is_empty() {
        facts.last_user_text.clone()
    } else if let Some(error) = response_content.as_ref().and_then(|content| content.error.clone())
    {
        error
    } else {
        entry
            .llm
            .as_ref()
            .map(|llm| redactor.redact_text(&utf8(&llm.response_summary)).text)
            .unwrap_or_default()
    };

    let host = {
        let redacted =
            redactor.redact_text(&any_head.map(|head| head.host.clone()).unwrap_or_default());
        redactions += redacted.redactions as u32;
        redacted.text
    };
    let summary = ExchangeSummary {
        id: entry.id.clone(),
        seq: entry.seq,
        event_cursor: entry.cursor,
        started_at_ms,
        responded_at_ms,
        ended_at_ms,
        duration_ms: started_at_ms
            .zip(ended_at_ms)
            .map(|(started, ended)| ended.saturating_sub(started)),
        timing_precision: precision,
        transport: any_head.map(|head| head.transport.clone()).unwrap_or_default(),
        method: any_head.map(|head| head.method.clone()).unwrap_or_default(),
        route: format!("{host}{path}"),
        host,
        path,
        status,
        state,
        inference,
        api,
        model,
        stream: facts.stream
            || response_content.as_ref().is_some_and(|content| content.event_count > 0),
        usage,
        account: entry
            .llm
            .as_ref()
            .and_then(|llm| llm.serving_credential_account.as_ref())
            .map(|account| utf8(account)),
        thread_id: String::new(),
        message_count: if conversation.is_some() {
            facts.message_count
        } else {
            entry.llm.as_ref().map_or(0, |llm| llm.message_count)
        },
        tool_calls: tool_calls.clone(),
        tool_results: facts.tool_result_ids.len() as u32,
        stop_reason: response_content.as_ref().and_then(|content| content.stop_reason.clone()),
        preview: truncate_chars(&preview_source, PREVIEW_CHARS),
        request_bytes: request.as_ref().map_or(0, |part| part.body.len() as u64),
        response_bytes: response.as_ref().map_or(0, |part| part.body.len() as u64),
        redactions: upstream_redactions + redactions,
        bodies,
        origin: ExchangeOrigin::Session,
        prompt_delta: None,
        cost_usd: None,
        cost_breakdown: None,
    };
    let mut summary = summary;
    if let Some((total, breakdown)) = cost_usd(
        summary.api,
        summary.model.as_deref(),
        &summary.usage,
        summary.started_at_ms,
    ) {
        summary.cost_usd = Some(total);
        summary.cost_breakdown = Some(breakdown);
    }
    let prompt = conversation.as_ref().and_then(PromptPrint::of);

    let key = if !inference {
        ThreadKey::Other
    } else if conversation.is_none() {
        // No body: the `LlmRequest`'s own classification is all there is.
        if entry.llm.as_ref().is_none_or(|llm| llm.is_session_tied) {
            ThreadKey::SessionTied
        } else {
            ThreadKey::Auxiliary
        }
    } else if !facts.has_conversation && facts.previous_response_id.is_none() {
        ThreadKey::Other
    } else {
        ThreadKey::Keyed(threads::thread_key(
            api,
            &facts.system_text,
            &facts.first_user_text,
        ))
    };
    let launches = response_content
        .as_ref()
        .map(|content| {
            content
                .blocks
                .iter()
                .filter(|block| block.kind == BlockKind::ToolUse)
                .filter_map(|block| {
                    let texts = launch_texts(block.input.as_deref().unwrap_or_default());
                    (!texts.is_empty()).then(|| (block.tool_id.clone().unwrap_or_default(), texts))
                })
                .collect()
        })
        .unwrap_or_default();
    let thread = ThreadInput {
        id: entry.id.clone(),
        seq: entry.seq,
        start_ms: started_at_ms.unwrap_or(0),
        end_ms: ended_at_ms.or(started_at_ms).unwrap_or(0),
        key,
        first_user_text: threads::normalize_text(&facts.first_user_text),
        launches,
        result_ids: facts.tool_result_ids.clone(),
        response_id: response_content.as_ref().and_then(|content| content.response_id.clone()),
        previous_response_id: facts.previous_response_id.clone(),
        has_tool_calls: !tool_calls.is_empty(),
    };

    Derived {
        detail: ExchangeDetail {
            summary,
            request,
            response,
            conversation,
            response_content,
        },
        thread,
        prompt,
    }
}
