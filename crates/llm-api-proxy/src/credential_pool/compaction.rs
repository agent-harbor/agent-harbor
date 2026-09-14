// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Keep a thread's compaction on the provider's prompt cache.
//!
//! Codex compacts on the server only for a provider it recognises as OpenAI or
//! Azure (`ConfiguredModelProvider::capabilities`,
//! <https://github.com/openai/codex/blob/rust-v0.154.0/codex-rs/model-provider/src/provider.rs>).
//! A pooled provider is neither, so Codex compacts locally: it sends the
//! thread's history back with a summarization prompt and no tools
//! (`run_compact_task_inner_impl`,
//! <https://github.com/openai/codex/blob/rust-v0.154.0/codex-rs/core/src/compact.rs>).
//! Captured against a recording server, that request matched the thread's
//! ordinary calls except for its leading `additional_tools` item: the tool list
//! was empty, and the item's `id`, which Codex derives from that list
//! (`build_responses_request`,
//! <https://github.com/openai/codex/blob/rust-v0.154.0/codex-rs/core/src/client.rs>),
//! differed. Tool definitions open the rendered prompt, so the provider
//! re-processed the whole history with nothing from cache, typically 180,000 to
//! 240,000 tokens, on every pooled compaction.
//!
//! The pool keeps each thread's tool definitions from its ordinary calls and
//! splices them back into the thread's compaction requests, with `tool_choice`
//! set to `none`: Codex takes the summary from the reply's last assistant
//! message, so the model must not answer with a tool call instead. The splice
//! works on the request's bytes rather than re-serializing it, because this
//! build of `serde_json` does not keep object key order, and a request the
//! member's own account serves must otherwise stay exactly as Codex sent it.

use std::ops::Range;

use axum::http::HeaderMap;
use bytes::Bytes;
use serde::Deserialize;
use serde_json::{Value, value::RawValue};

const TURN_METADATA: &str = "x-codex-turn-metadata";
const ADDITIONAL_TOOLS: &str = "additional_tools";

/// A thread's tool definitions, as the exact bytes its ordinary calls carried.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ToolSurface {
    /// The model those calls named. Tool sets differ between models, so a
    /// compaction on another model gets nothing restored.
    model: String,
    /// The whole leading `additional_tools` input item, `id` included.
    item: Option<Bytes>,
    /// The top-level `tools` array, which requests without that item use.
    field: Option<Bytes>,
}

impl ToolSurface {
    /// Bytes retained, for bounding the table that keeps surfaces.
    pub(super) fn retained_bytes(&self) -> usize {
        self.model.len()
            + self.item.as_ref().map_or(0, Bytes::len)
            + self.field.as_ref().map_or(0, Bytes::len)
    }
}

/// Where the parts this module rewrites sit in a request body. Borrowed from
/// the body, so each value's position is known; a body with a duplicate key
/// fails to parse here, and is then left alone.
#[derive(Deserialize)]
struct Outline<'a> {
    #[serde(borrow)]
    input: Option<Vec<&'a RawValue>>,
    #[serde(borrow)]
    tools: Option<&'a RawValue>,
    #[serde(borrow)]
    tool_choice: Option<&'a RawValue>,
}

/// The byte range a borrowed value occupies in `body`, checked rather than
/// assumed.
fn span(body: &[u8], raw: &RawValue) -> Option<Range<usize>> {
    let text = raw.get().as_bytes();
    let start = (text.as_ptr() as usize).checked_sub(body.as_ptr() as usize)?;
    let end = start.checked_add(text.len())?;
    (body.get(start..end)? == text).then_some(start..end)
}

/// Codex's request kind (`turn`, `compaction`, `prewarm`, `memory`), from the
/// turn metadata it sends as a header and repeats in `client_metadata`.
pub(super) fn request_kind(headers: &HeaderMap, request: &Value) -> Option<String> {
    let header = headers.get(TURN_METADATA).and_then(|value| value.to_str().ok());
    let body = request
        .get("client_metadata")
        .and_then(|metadata| metadata.get(TURN_METADATA))
        .and_then(Value::as_str);
    [header, body].into_iter().flatten().find_map(|metadata| {
        let metadata: Value = serde_json::from_str(metadata).ok()?;
        let kind = metadata.get("request_kind")?.as_str()?;
        // A plain word, as Codex writes it; it is also logged.
        ((1..=32).contains(&kind.len())
            && kind.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        .then(|| kind.to_owned())
    })
}

fn tool_count(tools: Option<&Value>) -> Option<usize> {
    tools?.as_array().map(Vec::len)
}

/// The leading input item's tool count, when that item is `additional_tools`.
fn leading_item_tools(request: &Value) -> Option<usize> {
    let item = request.get("input")?.as_array()?.first()?;
    (item.get("type")?.as_str()? == ADDITIONAL_TOOLS)
        .then(|| tool_count(item.get("tools")))
        .flatten()
}

/// The tool definitions an ordinary call carries, if it carries any.
/// `request` must be `body` parsed.
pub(super) fn tool_surface(body: &[u8], request: &Value) -> Option<ToolSurface> {
    let model = request.get("model")?.as_str()?.to_owned();
    let has_item = leading_item_tools(request).is_some_and(|count| count > 0);
    let has_field = tool_count(request.get("tools")).is_some_and(|count| count > 0);
    if !has_item && !has_field {
        return None;
    }
    let outline: Outline = serde_json::from_slice(body).ok()?;
    let copy = |raw: &RawValue| span(body, raw).map(|range| Bytes::copy_from_slice(&body[range]));
    let item = if has_item {
        Some(copy(outline.input.as_ref()?.first()?)?)
    } else {
        None
    };
    let field = if has_field {
        Some(copy(outline.tools?)?)
    } else {
        None
    };
    Some(ToolSurface { model, item, field })
}

/// A compaction request with its thread's tools restored: the new body and its
/// parsed form. `None` when the request already carries tools, names another
/// model, or has nothing the surface can fill. `request` must be `body` parsed.
pub(super) fn restore_tools(
    body: &[u8],
    request: &Value,
    surface: &ToolSurface,
) -> Option<(Bytes, Value)> {
    if request.get("model")?.as_str()? != surface.model {
        return None;
    }
    let outline: Outline = serde_json::from_slice(body).ok()?;
    let mut edits: Vec<(Range<usize>, &[u8])> = Vec::new();
    if let (Some(item), Some(0)) = (&surface.item, leading_item_tools(request)) {
        edits.push((span(body, outline.input.as_ref()?.first()?)?, item));
    }
    if let (Some(field), Some(0)) = (&surface.field, tool_count(request.get("tools"))) {
        edits.push((span(body, outline.tools?)?, field));
    }
    if edits.is_empty() {
        return None;
    }
    // The tools are back only so the prompt matches the thread's cached
    // prefix. The model is to summarise, not to call one of them.
    const NONE: &[u8] = br#""none""#;
    const INSERTED: &[u8] = br#""tool_choice":"none","#;
    match outline.tool_choice {
        Some(raw) => edits.push((span(body, raw)?, NONE)),
        None => {
            // No `tool_choice` yet: add one as the object's first member. The
            // object has at least `input` in it, so the comma is followed by a
            // member.
            let open = body.iter().position(|byte| !byte.is_ascii_whitespace())?;
            (body[open] == b'{').then_some(())?;
            edits.push((open + 1..open + 1, INSERTED));
        }
    }
    edits.sort_by_key(|(range, _)| range.start);
    let mut restored =
        Vec::with_capacity(body.len() + edits.iter().map(|(_, bytes)| bytes.len()).sum::<usize>());
    let mut cursor = 0;
    for (range, replacement) in edits {
        // Distinct members and elements never overlap; refuse if they seem to.
        if range.start < cursor {
            return None;
        }
        restored.extend_from_slice(&body[cursor..range.start]);
        restored.extend_from_slice(replacement);
        cursor = range.end;
    }
    restored.extend_from_slice(&body[cursor..]);
    let value = serde_json::from_slice(&restored).ok()?;
    Some((Bytes::from(restored), value))
}
