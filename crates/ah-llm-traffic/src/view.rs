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

use std::collections::{BTreeMap, HashMap};

use ah_credentials::traffic_redaction::{
    TrafficRedactor, is_sensitive_header_name, redaction_marker,
};
use ah_rest_api_contract::{
    LLM_TRAFFIC_PART_REQUEST, LLM_TRAFFIC_PART_RESPONSE, LlmTrafficHead, SessionEvent,
    SessionLlmRequestEvent,
};

use crate::filter::TrafficFilter;
use crate::model::{
    ApiKind, BlockKind, BodiesState, CapNotice, ExchangeDetail, ExchangeState, ExchangeSummary,
    PartView, TimingPrecision, TrafficLinks, TrafficList, TrafficThread, TrafficUpdate, Usage,
};
use crate::parse::{self, RequestFacts};
use crate::threads::{self, ThreadInput, ThreadKey};

/// Longest preview, in characters.
pub const PREVIEW_CHARS: usize = 200;

/// The chunks of one part, as they arrive.
#[derive(Debug, Clone, Default)]
struct RawPart {
    head: Option<LlmTrafficHead>,
    chunk_count: u32,
    chunks: BTreeMap<u32, String>,
}

impl RawPart {
    fn missing_chunks(&self) -> Vec<u32> {
        (0..self.chunk_count).filter(|index| !self.chunks.contains_key(index)).collect()
    }

    fn body(&self) -> String {
        self.chunks.values().map(String::as_str).collect()
    }
}

/// What is derived from an exchange's raw parts, recomputed when they change.
#[derive(Debug, Clone, Default)]
struct Derived {
    detail: ExchangeDetail,
    thread: ThreadInput,
}

#[derive(Debug, Clone, Default)]
struct Entry {
    id: String,
    seq: u32,
    cursor: u64,
    first_ts: u64,
    last_ts: u64,
    request: Option<RawPart>,
    response: Option<RawPart>,
    llm: Option<SessionLlmRequestEvent>,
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
            if let Some(index) = view.apply(cursor, event) {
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

    /// Apply one event; the index of the entry it changed.
    fn apply(&mut self, cursor: u64, event: &SessionEvent) -> Option<usize> {
        match event {
            SessionEvent::LlmTraffic(chunk) => {
                self.captured = true;
                let id = utf8(&chunk.exchange_id);
                let index = self.entry_for(&id, cursor, chunk.timestamp);
                let entry = &mut self.entries[index];
                let part = match utf8(&chunk.part).as_str() {
                    LLM_TRAFFIC_PART_REQUEST => entry.request.get_or_insert_with(RawPart::default),
                    LLM_TRAFFIC_PART_RESPONSE => {
                        entry.response.get_or_insert_with(RawPart::default)
                    }
                    _ => return None,
                };
                part.chunk_count = part.chunk_count.max(chunk.chunk_count);
                if chunk.chunk_index == 0 && !chunk.head.is_empty() {
                    part.head = serde_json::from_slice(&chunk.head).ok();
                }
                part.chunks.insert(chunk.chunk_index, utf8(&chunk.body));
                Some(index)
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
                Some(index)
            }
            SessionEvent::LlmTrafficCapReached(notice) => {
                self.cap.get_or_insert_with(|| CapNotice {
                    captured_bytes: notice.captured_bytes,
                    max_bytes: notice.max_bytes,
                    dropped_exchange_id: utf8(&notice.dropped_exchange_id),
                });
                None
            }
            _ => None,
        }
    }

    /// Apply one live event and return the updates a client needs: the
    /// changed exchange, the thread list when it changed, and the cap notice
    /// the first time it appears.
    pub fn push(&mut self, cursor: u64, event: &SessionEvent) -> Vec<TrafficUpdate> {
        let had_cap = self.cap.is_some();
        let changed = self.apply(cursor, event);
        let mut updates = Vec::new();
        if let Some(index) = changed {
            self.entries[index].derived = None;
            let before = self.threads.clone();
            let before_ids = self.thread_ids.clone();
            self.refresh_threads();
            // An exchange whose thread changed (a `previous_response_id`
            // resolved later) is resent too.
            let moved: Vec<usize> = (0..self.thread_ids.len())
                .filter(|other| {
                    *other != index
                        && before_ids.get(*other).is_some_and(|old| *old != self.thread_ids[*other])
                })
                .collect();
            for other in moved {
                updates.push(TrafficUpdate::Exchange(Box::new(self.summary_at(other))));
            }
            updates.push(TrafficUpdate::Exchange(Box::new(self.summary_at(index))));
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
    }

    fn summary_at(&mut self, index: usize) -> ExchangeSummary {
        let thread_id = self.thread_ids[index].clone();
        let mut summary = self.derived(index).detail.summary.clone();
        summary.thread_id = thread_id;
        summary
    }

    fn detail_at(&mut self, index: usize) -> ExchangeDetail {
        let thread_id = self.thread_ids[index].clone();
        let mut detail = self.derived(index).detail.clone();
        detail.summary.thread_id = thread_id;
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
        }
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
fn part_view(redactor: &TrafficRedactor, part: &RawPart, redactions: &mut u32) -> PartView {
    let head = part.head.clone().unwrap_or_default();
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

fn derive(redactor: &TrafficRedactor, entry: &Entry) -> Derived {
    let mut redactions = 0_u32;
    let request_head = entry.request.as_ref().and_then(|part| part.head.clone());
    let response_head = entry.response.as_ref().and_then(|part| part.head.clone());
    let any_head = request_head.as_ref().or(response_head.as_ref());
    let upstream_redactions = request_head.as_ref().map_or(0, |head| head.redactions)
        + response_head.as_ref().map_or(0, |head| head.redactions);

    let request = entry.request.as_ref().map(|part| part_view(redactor, part, &mut redactions));
    let response = entry.response.as_ref().map(|part| part_view(redactor, part, &mut redactions));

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
        || (entry.request.is_some() && entry.response.is_none())
    {
        ExchangeState::Incomplete
    } else {
        ExchangeState::Complete
    };

    let bodies = if entry.request.is_none() && entry.response.is_none() {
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
            let ended = (entry.response.is_some() || entry.request.is_some())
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
    };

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
    }
}
