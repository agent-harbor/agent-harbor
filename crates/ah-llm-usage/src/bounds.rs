// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A usage record within the hub's bounds (`specs/LLM-Request-Capture.md`
//! LRC-AREQ1, "Records within the hub's bounds").
//!
//! The hub refuses a record over one of the `LLM_USAGE_*_MAX` bounds of
//! `POST /api/v1/llm-proxy/usage`, and a refused record is lost with its
//! token counts. It cannot read a post that is nested past its JSON parser's
//! limit at all ([`RAW_USAGE_DEPTH_MAX`]). [`bound_usage_event`] gives up what
//! a record can do without and never a scalar count. Every size is measured as the hub measures it,
//! on the record it has read back from JSON: text is UTF-8 with invalid bytes
//! replaced, the provider's object and the window headers are written without
//! the whitespace the provider may have sent, and bytes that are not a JSON
//! object are whatever the contract's reader makes of them.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use ah_llm_cost::live_usage::{OMITTED_HEADERS_ENTRY, digest_request_id};
use ah_llm_cost::{
    JSON_DEPTH_MAX, nesting_depth, read_json, reduce_raw_usage, rename_provider_marker,
};
use ah_rest_api_contract::{
    LLM_USAGE_RAW_USAGE_BYTES_MAX, LLM_USAGE_RECORD_BYTES_MAX, LLM_USAGE_TEXT_MAX,
    LLM_USAGE_WINDOW_HEADERS_BYTES_MAX, LLM_USAGE_WINDOW_HEADERS_MAX, ModalityTokenUsage,
    SessionLlmUsageEvent,
};
use serde_json::{Map, Value};

/// What ends a text that was cut.
const CUT_MARK: &str = "…";

/// The most nested levels of a record's provider usage object. The hub's
/// parser reads at most [`JSON_DEPTH_MAX`] levels, and a post puts 5 around the
/// object: the batch, its `items`, the item, its `record` and the record's
/// `usage`. The other 10 are a margin.
const RAW_USAGE_DEPTH_MAX: usize = JSON_DEPTH_MAX - 5 - 10;

/// The headers of the plan's usage windows, which the account limits and the
/// spending figures read; the last ones given up.
const PLAN_WINDOW_PREFIXES: [&str; 3] = [
    "anthropic-ratelimit-unified-",
    "x-codex-primary-",
    "x-codex-secondary-",
];

/// Bring `record` under every bound the hub refuses a record for; whether
/// that changed it. A record under every bound is left byte for byte as it is.
///
/// - An over-long text is cut and ends in `…`; an over-long request id is
///   replaced by its digest ([`digest_request_id`]).
/// - Too many or too large window headers: the plan windows are kept first,
///   and [`OMITTED_HEADERS_ENTRY`] counts what was left out.
/// - A provider usage object over its bound, or nested more than 112 levels
///   deep, is reduced ([`ah_llm_cost::reduce_raw_usage`]).
/// - A record still over its own bound adds up its per-modality counts of one
///   phase and modality, then reduces the object further, then gives up the
///   per-modality counts, whose room the object gets. What is left (the
///   texts, the headers, the scalar counts and the object's priced members,
///   each at its bound) is under the record's bound.
///
/// The hub's checks of a record's form (window headers that are not an object
/// of strings, a session id that is not the item's) are no size and are not
/// answered here.
pub fn bound_usage_event(record: &mut SessionLlmUsageEvent) -> bool {
    let mut changed = bound_request_id(&mut record.request_id);
    for text in [
        Some(&mut record.role),
        Some(&mut record.model),
        Some(&mut record.source),
        record.account.as_mut(),
        record.provider_host.as_mut(),
    ]
    .into_iter()
    .flatten()
    {
        changed |= bound_text(text);
    }
    changed |= bound_window_headers(&mut record.window_headers);

    // The object as the provider sent it, from which every reduction starts.
    let reported = record.usage.as_ref().and_then(|usage| usage.raw_provider_usage_json.clone());
    if let Some(bounded) = reported.as_deref().and_then(bounded_raw_usage) {
        if let Some(usage) = record.usage.as_mut() {
            Arc::make_mut(usage).raw_provider_usage_json = Some(bounded);
        }
        changed = true;
    }
    if is_over(record) {
        fit_record(record, reported.as_deref().map(object_of).as_deref());
        changed = true;
    }
    changed
}

/// The bytes the hub counts for `record`: it reads the record from JSON and
/// writes it again, which can take more than the producer's own JSON. A raw
/// array of byte values, for one, is read as those bytes.
fn hub_bytes(record: &SessionLlmUsageEvent) -> usize {
    let Ok(sent) = serde_json::to_vec(record) else {
        return 0;
    };
    serde_json::from_slice::<SessionLlmUsageEvent>(&sent)
        .and_then(|read| serde_json::to_vec(&read))
        .map_or(sent.len(), |read| read.len())
}

/// Whether `record` is over the record's bound.
fn is_over(record: &SessionLlmUsageEvent) -> bool {
    hub_bytes(record) > LLM_USAGE_RECORD_BYTES_MAX
}

/// The bytes `record` leaves for the provider's object, which is itself
/// bounded.
fn room_for_object(record: &SessionLlmUsageEvent) -> usize {
    const EMPTY: &[u8] = b"{}";
    let mut without = record.clone();
    if let Some(usage) = without.usage.as_mut().map(Arc::make_mut) {
        usage.raw_provider_usage_json = Some(EMPTY.to_vec());
    }
    (LLM_USAGE_RECORD_BYTES_MAX + EMPTY.len())
        .saturating_sub(hub_bytes(&without))
        .min(LLM_USAGE_RAW_USAGE_BYTES_MAX)
}

/// Give up detail of `record`'s usage, in the order of
/// [`bound_usage_event`], until the record is under its bound. `reported` is
/// the provider's whole usage object.
fn fit_record(record: &mut SessionLlmUsageEvent, reported: Option<&[u8]>) {
    let Some(usage) = record.usage.as_mut().map(Arc::make_mut) else {
        return;
    };
    let details = usage.modality_details.len() as u64;
    usage.modality_details = added_up(&usage.modality_details);

    if !is_over(record) {
        return;
    }
    if let Some(reported) = reported {
        let room = room_for_object(record);
        if let Some(usage) = record.usage.as_mut().map(Arc::make_mut) {
            usage.raw_provider_usage_json =
                Some(reduce_raw_usage(reported, room, RAW_USAGE_DEPTH_MAX, 0));
        }
    }

    if details == 0 || !is_over(record) {
        return;
    }
    if let Some(usage) = record.usage.as_mut().map(Arc::make_mut) {
        usage.modality_details.clear();
    }
    // Without the counts there is room again for more of the object.
    let room = room_for_object(record);
    if let Some(usage) = record.usage.as_mut().map(Arc::make_mut) {
        usage.raw_provider_usage_json = Some(reduce_raw_usage(
            reported.unwrap_or_default(),
            room,
            RAW_USAGE_DEPTH_MAX,
            details,
        ));
    }
}

/// `details` with the entries of one phase and modality added together, each
/// where the first of them was.
fn added_up(details: &[ModalityTokenUsage]) -> Vec<ModalityTokenUsage> {
    let mut sums: Vec<ModalityTokenUsage> = Vec::new();
    let mut places: HashMap<(u8, &[u8]), usize> = HashMap::new();
    for detail in details {
        let next = sums.len();
        let place = *places.entry((detail.phase as u8, detail.modality.as_slice())).or_insert(next);
        match sums.get_mut(place) {
            Some(sum) => sum.tokens = sum.tokens.saturating_add(detail.tokens),
            None => sums.push(detail.clone()),
        }
    }
    sums
}

/// `json` as the hub reads it back from the record's JSON form: a JSON string
/// is its text, and an array of byte values those bytes.
fn as_read(json: &[u8]) -> Cow<'_, [u8]> {
    match serde_json::from_slice::<Value>(json) {
        Ok(Value::String(text)) => Cow::Owned(text.into_bytes()),
        Ok(Value::Array(items)) => Cow::Owned(
            items
                .iter()
                .map(|item| item.as_u64().and_then(|byte| u8::try_from(byte).ok()))
                .collect::<Option<Vec<u8>>>()
                .unwrap_or_else(|| serde_json::to_vec(&items).unwrap_or_default()),
        ),
        Ok(value) => Cow::Owned(serde_json::to_vec(&value).unwrap_or_default()),
        Err(_) => match String::from_utf8_lossy(json) {
            Cow::Borrowed(_) => Cow::Borrowed(json),
            Cow::Owned(text) => Cow::Owned(text.into_bytes()),
        },
    }
}

/// The object `raw` stands for: `raw` itself, or the text in it when it is a
/// JSON string (or an array of byte values), which the hub reads as that text.
fn object_of(raw: &[u8]) -> Cow<'_, [u8]> {
    match serde_json::from_slice::<Value>(raw) {
        Ok(Value::String(_) | Value::Array(_)) => as_read(raw),
        _ => Cow::Borrowed(raw),
    }
}

/// Keep a provider's own member with the marker's name under another name
/// ([`rename_provider_marker`]), so that a reader finds a marker only where
/// this crate reduced the object. For a record as it is built, before
/// [`bound_usage_event`]: in one that is already built the member is ours.
pub(crate) fn rename_marker_of_provider(record: &mut SessionLlmUsageEvent) {
    let Some(raw) = record.usage.as_ref().and_then(|usage| usage.raw_provider_usage_json.as_ref())
    else {
        return;
    };
    let Ok(mut document) = serde_json::from_slice::<Value>(&as_read(raw)) else {
        return;
    };
    if rename_provider_marker(&mut document) {
        if let Some(usage) = record.usage.as_mut().map(Arc::make_mut) {
            usage.raw_provider_usage_json = serde_json::to_vec(&document).ok();
        }
    }
}

/// The nested levels of `json`; 0 for bytes that are not JSON, which a record
/// carries as text.
fn levels(json: &[u8]) -> usize {
    read_json::<Value>(json).map_or(0, |value| nesting_depth(&value))
}

/// Leave out of `raw`, the usage object of a recording's `LlmRequest` event,
/// the members that nest it too deeply for the hub's answers to be read, as in
/// a usage record ([`ah_llm_cost::reduce_raw_usage`]). `raw` of any size is
/// unchanged when it has none.
pub fn bound_usage_nesting(raw: Vec<u8>) -> Vec<u8> {
    if levels(&raw) > RAW_USAGE_DEPTH_MAX {
        reduce_raw_usage(&raw, usize::MAX, RAW_USAGE_DEPTH_MAX, 0)
    } else {
        raw
    }
}

/// The provider's usage object `raw` within its bounds; `None` when it already
/// is. Whitespace goes first: an object that then fits is whole.
fn bounded_raw_usage(raw: &[u8]) -> Option<Vec<u8>> {
    let read = as_read(raw);
    let within = |bytes: &[u8]| bytes.len() <= LLM_USAGE_RAW_USAGE_BYTES_MAX;
    if !within(&read) || levels(&read) > RAW_USAGE_DEPTH_MAX {
        Some(reduce_raw_usage(
            &object_of(raw),
            LLM_USAGE_RAW_USAGE_BYTES_MAX,
            RAW_USAGE_DEPTH_MAX,
            0,
        ))
    } else if within(raw) || !within(&as_read(&read)) {
        // The hub takes both. In the second case what it reads (the text of a
        // JSON string) would take more if it were sent instead.
        None
    } else {
        Some(read.into_owned())
    }
}

/// Cut `text` when it is over the bound of a text field.
fn bound_text(text: &mut Vec<u8>) -> bool {
    let read = String::from_utf8_lossy(text);
    if read.len() <= LLM_USAGE_TEXT_MAX {
        return false;
    }
    let mut end = (LLM_USAGE_TEXT_MAX - CUT_MARK.len()).min(read.len());
    while !read.is_char_boundary(end) {
        end -= 1;
    }
    let cut = format!("{}{CUT_MARK}", &read[..end]).into_bytes();
    *text = cut;
    true
}

/// Replace `request_id` by its digest when it is over the bound of a text
/// field: a cut id could name two requests.
fn bound_request_id(request_id: &mut Vec<u8>) -> bool {
    if String::from_utf8_lossy(request_id).len() <= LLM_USAGE_TEXT_MAX {
        return false;
    }
    *request_id = digest_request_id(request_id).into_bytes();
    true
}

/// Bring the window headers under their two bounds.
fn bound_window_headers(headers: &mut Option<Vec<u8>>) -> bool {
    let Some(json) = headers.as_deref() else {
        return false;
    };
    let read = as_read(json);
    let within = |bytes: usize| bytes <= LLM_USAGE_WINDOW_HEADERS_BYTES_MAX;
    let parsed = serde_json::from_slice::<Map<String, Value>>(&read).ok();
    let count = parsed.as_ref().map_or(0, Map::len);
    let bounded = if count <= LLM_USAGE_WINDOW_HEADERS_MAX && within(read.len()) {
        if within(json.len()) {
            return false;
        }
        Some(read.into_owned())
    } else {
        // Bytes over the bound that are no object hold no header to keep.
        parsed.map(fewer_headers)
    };
    *headers = bounded;
    true
}

/// As many of `headers` as fit both bounds with the entry that counts the
/// others: the plan windows first, then the others, shortest first in each.
fn fewer_headers(headers: Map<String, Value>) -> Vec<u8> {
    let entry_bytes = |name: &str, value: &Value| {
        serde_json::to_vec(&(name, value)).map_or(usize::MAX, |entry| entry.len())
    };
    let count_entry = |omitted: usize| Value::String(omitted.to_string());
    let total = headers.len();
    // `["name","value"]` is as long as `"name":"value",` and one more.
    let mut left = LLM_USAGE_WINDOW_HEADERS_BYTES_MAX
        .saturating_sub(2 + entry_bytes(OMITTED_HEADERS_ENTRY, &count_entry(total)));
    let mut ordered = headers
        .into_iter()
        .map(|(name, value)| {
            let plan = PLAN_WINDOW_PREFIXES.iter().any(|prefix| name.starts_with(prefix));
            (!plan, entry_bytes(&name, &value), name, value)
        })
        .collect::<Vec<_>>();
    ordered.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    let mut kept = Map::new();
    for (_, bytes, name, value) in ordered {
        if kept.len() + 1 < LLM_USAGE_WINDOW_HEADERS_MAX && bytes <= left {
            left -= bytes;
            kept.insert(name, value);
        }
    }
    let omitted = total - kept.len();
    kept.insert(OMITTED_HEADERS_ENTRY.to_string(), count_entry(omitted));
    serde_json::to_vec(&kept).unwrap_or_default()
}

#[cfg(test)]
#[path = "bounds_tests.rs"]
mod tests;
