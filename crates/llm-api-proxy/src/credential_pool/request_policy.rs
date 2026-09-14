// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Borrowing shares inference capacity, never access to the donor's stored data.
//! Accept an explicit inline request vocabulary so new provider features cannot
//! silently introduce account-data access through the otherwise fixed endpoint.
//! https://developers.openai.com/api/reference/python/resources/responses/methods/create

use axum::http::{HeaderMap, HeaderValue};
use serde_json::Value;

/// Top-level Responses fields the pool understands. Anything else stops a
/// request from borrowing until it has been reviewed and classified here.
const KNOWN_FIELDS: [&str; 28] = [
    "model",
    "instructions",
    "input",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "reasoning",
    "store",
    "stream",
    "include",
    "text",
    "service_tier",
    "metadata",
    "prompt_cache_key",
    "prompt_cache_retention",
    "max_output_tokens",
    "max_tool_calls",
    "temperature",
    "top_p",
    "top_logprobs",
    "truncation",
    "safety_identifier",
    "user",
    "stream_options",
    "client_metadata",
    "background",
    "previous_response_id",
    "conversation",
];

/// Why a request cannot be served by an account other than the caller's own,
/// or `None` when it can.
///
/// The reason names only a field, item type or tool type, never content, so it
/// is safe to log and to return to the borrower. Without it, a conversation
/// that cannot borrow fails with a bare refusal once its owner's subscription
/// runs out, and nothing says which part of the conversation was the problem.
pub(super) fn shared_request_blocker(request: &Value) -> Option<String> {
    let Some(fields) = request.as_object() else {
        return Some("the request is not a JSON object".into());
    };
    if let Some(unknown) = fields.keys().find(|key| !KNOWN_FIELDS.contains(&key.as_str())) {
        return Some(format!("an unrecognised field `{}`", label(unknown)));
    }
    if request.get("store") != Some(&Value::Bool(false)) {
        return Some("`store` not set to false".into());
    }
    for key in ["previous_response_id", "conversation"] {
        if request.get(key).is_some_and(|value| !value.is_null()) {
            return Some(format!("`{key}`, which refers to account-side state"));
        }
    }
    match request.get("input") {
        Some(Value::String(_)) => {}
        Some(Value::Array(items)) => {
            if let Some(reason) = items.iter().find_map(item_blocker) {
                return Some(reason);
            }
        }
        _ => return Some("no inline `input`".into()),
    }
    if let Some(tools) = request.get("tools") {
        let Some(tools) = tools.as_array() else {
            return Some("a `tools` field that is not a list".into());
        };
        if let Some(reason) = tools.iter().find_map(tool_blocker) {
            return Some(reason);
        }
    }
    request.get("tool_choice").and_then(|choice| {
        let named =
            choice.is_null() || matches!(choice.as_str(), Some("auto" | "none" | "required"));
        if named { None } else { tool_blocker(choice) }
    })
}

/// A client-supplied name, reduced to characters that cannot carry free text
/// into a log line or an error message.
fn label(raw: &str) -> String {
    raw.chars()
        .take(40)
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_.:-/".contains(c) {
                c
            } else {
                '?'
            }
        })
        .collect()
}

fn text_field(value: &Value, name: &str) -> bool {
    value.get(name).is_some_and(Value::is_string)
}

fn content_blocker(content: &Value) -> Option<String> {
    if content.is_string() {
        return None;
    }
    let Some(parts) = content.as_array() else {
        return Some("content that is neither text nor a list of parts".into());
    };
    parts.iter().find_map(|part| {
        // Stored files and remote URLs are deliberately excluded, including
        // URLs that might resolve to authenticated donor-account resources.
        if part.get("file_id").is_some_and(|id| !id.is_null()) {
            return Some("a reference to a stored file".into());
        }
        let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
        let inline = match kind {
            "input_text" | "output_text" | "summary_text" => text_field(part, "text"),
            "refusal" => text_field(part, "refusal"),
            "input_image" => part
                .get("image_url")
                .and_then(Value::as_str)
                .is_some_and(|url| url.starts_with("data:image/")),
            "input_file" => {
                text_field(part, "file_data") && part.get("file_url").is_none_or(Value::is_null)
            }
            // Provider-encrypted content the caller already holds, as Codex
            // records inside sub-agent messages. Like encrypted reasoning it is
            // carried inline and initiates no account-side lookup.
            "encrypted_content" => text_field(part, "encrypted_content"),
            _ => false,
        };
        (!inline).then(|| match kind {
            "input_image" => "an image that is not inline data".to_owned(),
            "input_file" => "a file that is not inline data".to_owned(),
            "" => "a content part without a type".to_owned(),
            other => format!("a content part of type `{}`", label(other)),
        })
    })
}

fn item_blocker(item: &Value) -> Option<String> {
    // Provider-assigned item IDs are account-scoped, but every real client
    // echoes the model's own output back verbatim and that output always
    // carries them. Rather than refuse the whole conversation, the borrowed
    // path removes them before dispatch; see `borrowed_request_body`.
    // An item that is *only* a reference still has no inline content and is
    // rejected below, so no account-side lookup can be initiated either way.
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("message");
    let content = match kind {
        "message" | "agent_message" => item.get("content"),
        "function_call_output" | "custom_tool_call_output" => item.get("output"),
        _ => None,
    };
    if let Some(reason) = content.and_then(content_blocker) {
        return Some(reason);
    }
    let inline = match kind {
        "message" => text_field(item, "role") && content.is_some(),
        // Multi-agent Codex threads (0.154) record what a sub-agent told its
        // parent. The text came from the borrower's own agents and travels
        // inline like any message; author and recipient are local agent paths.
        "agent_message" => {
            content.is_some()
                && ["author", "recipient"]
                    .iter()
                    .all(|field| item.get(*field).is_none_or(Value::is_string))
        }
        "function_call" => {
            text_field(item, "call_id") && text_field(item, "name") && text_field(item, "arguments")
        }
        "custom_tool_call" => {
            text_field(item, "call_id") && text_field(item, "name") && text_field(item, "input")
        }
        "function_call_output" | "custom_tool_call_output" => {
            text_field(item, "call_id") && content.is_some()
        }
        // Recent Codex clients declare their tool surface as an input item
        // instead of the top-level `tools` field. Hold it to exactly the same
        // rule: every nested tool must execute on the borrower's machine.
        "additional_tools" => {
            if let Some(reason) = item
                .get("tools")
                .and_then(Value::as_array)
                .and_then(|tools| tools.iter().find_map(tool_blocker))
            {
                return Some(reason);
            }
            text_field(item, "role") && item.get("tools").is_some_and(Value::is_array)
        }
        // An encrypted conversation summary from remote compaction, found in
        // threads compacted while signed in directly. Inline ciphertext only.
        "compaction" => text_field(item, "encrypted_content"),
        // Opaque reasoning content has already been supplied by the caller;
        // an ID alone must never initiate an account-side item lookup.
        "reasoning" => {
            item.get("summary").and_then(Value::as_array).is_some_and(|summary| {
                summary.iter().all(|part| {
                    part.get("type").and_then(Value::as_str) == Some("summary_text")
                        && text_field(part, "text")
                })
            }) && item
                .get("encrypted_content")
                .is_none_or(|value| value.is_null() || value.is_string())
        }
        _ => false,
    };
    (!inline).then(|| format!("an input item of type `{}`", label(kind)))
}

/// Why a tool would run with the donor's authority rather than on the
/// borrower's machine, or `None` for a local function tool.
fn tool_blocker(tool: &Value) -> Option<String> {
    match tool.get("type").and_then(Value::as_str) {
        Some("function" | "custom") if text_field(tool, "name") => None,
        Some(kind @ ("function" | "custom")) => Some(format!("a {kind} tool without a name")),
        Some("namespace") => match tool.get("tools").and_then(Value::as_array) {
            Some(tools) => tools.iter().find_map(tool_blocker),
            None => Some("a tool namespace without a tool list".into()),
        },
        // Hosted tools, connectors and file/vector-store search execute with
        // the donor's authority. Local function tools execute on the borrower.
        Some(kind) => Some(format!("the hosted tool `{}`", label(kind))),
        None => Some("a tool without a type".into()),
    }
}

/// Subscription-capacity signals relayed from a provider reply to the client.
///
/// They are relayed under the provider's own `x-codex-*` names on purpose. The
/// Codex CLI parses any `x-<id>-primary-used-percent` family into a rate-limit
/// bucket keyed by `<id>`, and shows the `codex` bucket as the session's native
/// usage. Renaming them (an earlier `x-ah-usage-*` scheme) still reached the
/// client, but filed under an unfamiliar bucket and without a reset time, so a
/// pooled session never showed usage the way a direct login does.
///
/// Only capacity and timing cross the boundary. The fields that identify a
/// donor or what they pay for are never relayed: plan tier
/// (`x-codex-active-limit`), per-model limit names (`x-codex-*-limit-name`),
/// credit balance and unlimited flags, and the limit-reached reason. The
/// absolute reset time *is* relayed: it equals the reply time plus the
/// reset-after duration that is also relayed, so it discloses nothing new,
/// and the client needs it to render when the window rolls over.
///
/// Header names follow the rate-limit headers returned by
/// `https://chatgpt.com/backend-api/codex/responses`.
pub(super) const USAGE_HEADERS: [(&str, f64); 8] = [
    ("x-codex-primary-used-percent", 1_000.0),
    ("x-codex-secondary-used-percent", 1_000.0),
    ("x-codex-primary-window-minutes", 10_000_000.0),
    ("x-codex-secondary-window-minutes", 10_000_000.0),
    ("x-codex-primary-reset-after-seconds", 100_000_000.0),
    ("x-codex-secondary-reset-after-seconds", 100_000_000.0),
    // Unix seconds; bounded well past any plausible reset without admitting
    // arbitrarily long values.
    ("x-codex-primary-reset-at", 100_000_000_000.0),
    ("x-codex-secondary-reset-at", 100_000_000_000.0),
];

/// Accept a plain non-negative decimal and nothing else.
///
/// Relaying the validated original string, rather than a re-formatted float,
/// keeps the client's parsing identical to a direct session, while the strict
/// character check guarantees no free-form provider text can reach a borrower.
fn capacity_value(raw: &str, max: f64) -> Option<HeaderValue> {
    let raw = raw.trim();
    let dots = raw.bytes().filter(|&b| b == b'.').count();
    let plain = !raw.is_empty()
        && raw.len() <= 24
        && dots <= 1
        && raw.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && !raw.starts_with('.')
        && !raw.ends_with('.');
    if !plain {
        return None;
    }
    let value: f64 = raw.parse().ok()?;
    (value.is_finite() && value <= max).then(|| HeaderValue::from_str(raw).ok())?
}

/// Relay the capacity signals present in `headers`, dropping anything absent,
/// malformed or implausible.
///
/// The holder applies this to the provider's reply and the pool applies it again
/// to the holder's reply. Re-validating at the pool means a misconfigured or
/// compromised holder still cannot push arbitrary text toward a borrower.
pub(super) fn relay_usage(headers: &HeaderMap) -> Vec<(&'static str, HeaderValue)> {
    USAGE_HEADERS
        .iter()
        .filter_map(|(name, max)| {
            let value = capacity_value(headers.get(*name)?.to_str().ok()?, *max)?;
            Some((*name, value))
        })
        .collect()
}

/// Build the body sent to an account other than the one the caller owns.
///
/// Two things are removed, both because they belong to a different party than
/// the account being asked to serve the request:
///
/// * Provider-assigned item IDs. The Responses API stamps an `id` on every
///   item it returns, so a client replaying its own conversation carries the
///   originating account's identifiers. Under `store: false` those IDs address
///   nothing server-side, so dropping them is lossless: inline content, item
///   order and encrypted reasoning all survive, and those are what
///   continuation depends on.
/// * `client_metadata`. It carries a stable installation ID alongside session,
///   thread and window identifiers, which together fingerprint the *borrower's*
///   machine. A donor account has no need for them and should not receive a
///   durable handle on a colleague's client. The provider accepts a turn
///   without the field.
///
/// Returns `None` when there was nothing to remove, so the common case still
/// forwards the caller's exact bytes rather than a re-serialization.
pub(super) fn borrowed_request_body(request: &Value) -> Option<Vec<u8>> {
    let mut stripped = request.clone();
    let object = stripped.as_object_mut()?;
    let mut removed = object.remove("client_metadata").is_some();
    if let Some(items) = object.get_mut("input").and_then(Value::as_array_mut) {
        for item in items.iter_mut() {
            if let Some(item) = item.as_object_mut() {
                removed |= item.remove("id").is_some();
            }
        }
    }
    removed.then(|| serde_json::to_vec(&stripped).ok()).flatten()
}
