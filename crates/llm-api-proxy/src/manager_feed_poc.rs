// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TEST-ONLY measurement stage for Manager option E: the proxy answers a Manager
//! baseline's journal-feed turns itself.
//!
//! This module exists only with the `manager-feed-poc` Cargo feature, which no
//! shipped binary enables. It is the measurement prototype the operator asked
//! for on 2026-11-13 (milestone M12, "Manager fork mechanisms, measured"), not
//! the production stage. The design under evaluation is
//! `specs/Active-Proxy.md` § "Journal-feed turns (Manager option E)". This
//! prototype uses that section's marked-prompt delivery, the one for agents
//! without a stream tool: the feed marker is read from the last user message only,
//! so a fork, which carries the fed entries in its history, is always
//! forwarded. The production stage tells the baseline apart by session identity
//! and receives entries as monitor notifications. Neither is needed to measure
//! what the provider caches.
//!
//! Two wires are read ([`FeedWire`]): Anthropic Messages (Claude Code) and
//! OpenAI Responses over HTTP (Codex). Codex's built-in `openai` provider
//! speaks Responses over a WebSocket, which this stage does not read; ah
//! launches Codex on an HTTP-only provider when `AH_CODEX_DISABLE_WEBSOCKETS=1`
//! (`crates/ah-agents/src/codex.rs`, `configure_no_websocket_provider`), and
//! the live measurement sets it.
//!
//! It is enabled by environment variables, read once:
//!
//! - `AH_TEST_MANAGER_FEED_MARKER`: the marker text. Without it the stage is off.
//! - `AH_TEST_MANAGER_FEED_WARM=1`: the cache-warming variant. Before answering,
//!   the stage sends the same request upstream with `max_tokens: 1` and without
//!   streaming, using the agent's own headers, and discards the output. The
//!   provider thereby writes a cache entry ending at the fed entry.
//! - `AH_TEST_MANAGER_FEED_UPSTREAM`: the warm call's origin, by default
//!   `https://api.anthropic.com`. The agent may reach the MITM through a
//!   loopback base URL, so the request's own host does not name the provider.
//! - `AH_TEST_MANAGER_FEED_LEDGER`: a JSONL file that gets one record per
//!   answered feed turn, with the warm call's status, latency and usage.
//!   Records hold no header values, so no credential reaches the ledger.
//! - `AH_TEST_MANAGER_FEED_LEDGER_BODIES=1`: each record also carries the
//!   answered request's JSON body under `request`, so a test can compare a
//!   fork's request with the feed request the provider never saw. Bodies hold
//!   the conversation, never a header.
//!
//! Warming is Anthropic-only: OpenAI caches a prefix automatically on any
//! request and charges no cache write, so a warm call would buy nothing a fork
//! does not get anyway, at the price of a full uncached prompt. A Responses
//! feed turn with warming on is answered unwarmed, and its record says so.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use serde_json::{Value, json};

use crate::monitor_bootstrap::SyntheticResponse;

/// The fixed reply to every feed turn: minimal assistant text, no tool use.
/// Some agents reject an empty model turn, so it is not empty
/// (Active-Proxy.md § Journal-feed turns, "The reply takes no action").
pub const FEED_REPLY_TEXT: &str = "Noted.";

/// The stage's settings, read from the environment once per process.
#[derive(Debug)]
pub struct FeedStage {
    marker: String,
    warm: bool,
    upstream: String,
    ledger: Option<Mutex<std::fs::File>>,
    ledger_path: Option<PathBuf>,
    ledger_bodies: bool,
}

/// The request wires the stage reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedWire {
    /// Anthropic Messages (`POST .../v1/messages`).
    Messages,
    /// OpenAI Responses over HTTP (`POST .../responses`: `/v1/responses` on
    /// the API, `/backend-api/codex/responses` for ChatGPT sign-in).
    Responses,
}

/// The wire of an inference request the stage may answer, from its method
/// and target. Token counting and every other endpoint are `None`.
pub fn feed_wire(method: &str, target: &str) -> Option<FeedWire> {
    if !method.eq_ignore_ascii_case("POST") {
        return None;
    }
    let path = target.split('?').next().unwrap_or(target).trim_end_matches('/');
    if path.ends_with("/v1/messages") {
        Some(FeedWire::Messages)
    } else if path.ends_with("/responses") {
        Some(FeedWire::Responses)
    } else {
        None
    }
}

/// The stage of this process, or `None` when it is off.
pub fn stage() -> Option<&'static FeedStage> {
    static STAGE: OnceLock<Option<FeedStage>> = OnceLock::new();
    STAGE.get_or_init(FeedStage::from_env).as_ref()
}

impl FeedStage {
    fn from_env() -> Option<Self> {
        let marker = std::env::var("AH_TEST_MANAGER_FEED_MARKER").ok()?;
        if marker.is_empty() {
            return None;
        }
        let warm = std::env::var("AH_TEST_MANAGER_FEED_WARM").is_ok_and(|v| v == "1");
        let upstream = std::env::var("AH_TEST_MANAGER_FEED_UPSTREAM")
            .unwrap_or_else(|_| "https://api.anthropic.com".to_string());
        let ledger_bodies =
            std::env::var("AH_TEST_MANAGER_FEED_LEDGER_BODIES").is_ok_and(|v| v == "1");
        let ledger_path = std::env::var_os("AH_TEST_MANAGER_FEED_LEDGER").map(PathBuf::from);
        let ledger = ledger_path.as_ref().and_then(|path| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|error| {
                    tracing::warn!(?path, %error, "manager feed PoC: cannot open the ledger")
                })
                .ok()
                .map(Mutex::new)
        });
        tracing::info!(
            warm,
            ?ledger_path,
            "manager feed PoC stage enabled (test only)"
        );
        Some(Self {
            marker,
            warm,
            upstream,
            ledger,
            ledger_path,
            ledger_bodies,
        })
    }

    /// Whether `payload`, a request on `wire`, is a feed turn: the text of its
    /// last message, which must be a user message, contains the marker.
    pub fn is_feed_turn(&self, wire: FeedWire, payload: &Value) -> bool {
        let text = match wire {
            FeedWire::Messages => last_user_text(payload),
            FeedWire::Responses => last_user_input_text(payload),
        };
        text.is_some_and(|text| text.contains(&self.marker))
    }

    /// Answer a feed turn on `wire`. With warming on, a Messages request first
    /// goes upstream with `max_tokens: 1` to the configured upstream origin
    /// plus `target`; a Responses request is never warmed (module docs).
    pub async fn answer(
        &self,
        wire: FeedWire,
        target: &str,
        headers: &[(String, String)],
        payload: &Value,
    ) -> SyntheticResponse {
        let mut record = json!({
            "kind": "manager_feed_turn",
            "origin": "agent_harbor_synthesized",
            "wire": format!("{wire:?}"),
            "reply": FEED_REPLY_TEXT,
            "warm": self.warm && wire == FeedWire::Messages,
            "at_ms": now_ms(),
        });
        if self.ledger_bodies {
            record["request"] = payload.clone();
        }
        let response = match wire {
            FeedWire::Messages => {
                if self.warm {
                    let warmed = warm_upstream(&self.upstream, target, headers, payload).await;
                    record["warm_call"] = warmed;
                }
                synthesize_text_turn(payload, FEED_REPLY_TEXT)
            }
            FeedWire::Responses => {
                if self.warm {
                    record["warm_skipped"] =
                        json!("responses wire: OpenAI writes no cache entry to buy");
                }
                synthesize_responses_text_turn(payload, FEED_REPLY_TEXT)
            }
        };
        self.append(&record);
        response
    }

    fn append(&self, record: &Value) {
        let Some(ledger) = &self.ledger else {
            return;
        };
        let Ok(mut file) = ledger.lock() else {
            return;
        };
        if let Err(error) = writeln!(file, "{record}") {
            tracing::warn!(path = ?self.ledger_path, %error, "manager feed PoC: ledger write failed");
        }
    }
}

/// The text of the last message when it is a user message: its string content,
/// or its text blocks joined. Trailing `system`-role messages are skipped:
/// Claude Code 2.1.322 ends a session's first request with one (its
/// `# Environment` block), after the user's prompt.
fn last_user_text(payload: &Value) -> Option<String> {
    let last = payload
        .get("messages")?
        .as_array()?
        .iter()
        .rev()
        .find(|message| message.get("role").and_then(Value::as_str) != Some("system"))?;
    if last.get("role")?.as_str()? != "user" {
        return None;
    }
    match last.get("content")? {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => Some(
            blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

/// The text of a Responses request's last conversation item when it is a user
/// message: its string content, or its `input_text` parts joined. Trailing
/// `developer`- and `system`-role messages are skipped, as Messages' trailing
/// `system` messages are; any other last item (a `function_call_output`, a
/// `reasoning` item, an assistant message) is not a feed turn.
///
/// The item grammar is <https://platform.openai.com/docs/api-reference/responses/create>
/// (`input`, "Input item list"); an item without `type` is a message.
fn last_user_input_text(payload: &Value) -> Option<String> {
    let last = payload.get("input")?.as_array()?.iter().rev().find(|item| {
        let role = item.get("role").and_then(Value::as_str);
        !(is_message(item) && matches!(role, Some("developer" | "system")))
    })?;
    if !is_message(last) || last.get("role")?.as_str()? != "user" {
        return None;
    }
    match last.get("content")? {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => Some(
            parts
                .iter()
                .filter(|part| part.get("type").and_then(Value::as_str) == Some("input_text"))
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

/// Whether a Responses input item is a message (`type: "message"`, or no
/// `type` at all, the shorthand form).
fn is_message(item: &Value) -> bool {
    match item.get("type") {
        None => true,
        Some(kind) => kind.as_str() == Some("message"),
    }
}

/// Headers never copied to the warm call: hop-by-hop and length headers, which
/// reqwest sets for the rewritten body, the encoding (the stage sends plain
/// JSON and reads a plain response), and HTTP/2 pseudo-headers.
fn copied_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    !(name.starts_with(':')
        || matches!(
            name.as_str(),
            "host"
                | "content-length"
                | "content-encoding"
                | "accept-encoding"
                | "connection"
                | "transfer-encoding"
                | "keep-alive"
                | "proxy-connection"
                | "te"
                | "upgrade"
        ))
}

/// Send `payload` upstream with `max_tokens: 1` and no streaming; return what
/// to record: the HTTP status, latency, usage or the error type. Never a body
/// or a header value.
async fn warm_upstream(
    upstream: &str,
    target: &str,
    headers: &[(String, String)],
    payload: &Value,
) -> Value {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    let client = CLIENT.get_or_init(reqwest::Client::new);
    let mut body = payload.clone();
    body["max_tokens"] = json!(1);
    body["stream"] = json!(false);
    let mut request =
        client.post(format!("{}{target}", upstream.trim_end_matches('/'))).json(&body);
    for (name, value) in headers.iter().filter(|(name, _)| copied_header(name)) {
        request = request.header(name, value);
    }
    let started = Instant::now();
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            let reply: Value = response.json().await.unwrap_or(Value::Null);
            json!({
                "status": status,
                "latency_ms": started.elapsed().as_millis() as u64,
                "usage": reply.get("usage").cloned().unwrap_or(Value::Null),
                "error_type": reply.pointer("/error/type").cloned().unwrap_or(Value::Null),
                "error_message": reply.pointer("/error/message").cloned().unwrap_or(Value::Null),
            })
        }
        Err(error) => json!({
            "status": Value::Null,
            "latency_ms": started.elapsed().as_millis() as u64,
            "transport_error": error.to_string(),
        }),
    }
}

/// A text-only Anthropic Messages response: an SSE stream when the request
/// streams, a JSON message otherwise. The grammar follows
/// <https://docs.anthropic.com/en/docs/build-with-claude/streaming>.
pub fn synthesize_text_turn(payload: &Value, text: &str) -> SyntheticResponse {
    let model = payload.get("model").and_then(Value::as_str).unwrap_or("unknown");
    let id = format!("msg_ahfeed_{}", uuid::Uuid::new_v4().simple());
    let usage = json!({
        "input_tokens": 0,
        "output_tokens": 0,
        "cache_creation_input_tokens": 0,
        "cache_read_input_tokens": 0
    });
    let message = json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "usage": usage
    });
    let streaming = payload.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let body = if streaming {
        let events = [
            (
                "message_start",
                json!({"type": "message_start", "message": {
                    "id": id, "type": "message", "role": "assistant", "model": model,
                    "content": [], "stop_reason": null, "stop_sequence": null, "usage": usage}}),
            ),
            (
                "content_block_start",
                json!({"type": "content_block_start", "index": 0,
                       "content_block": {"type": "text", "text": ""}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0,
                       "delta": {"type": "text_delta", "text": text}}),
            ),
            (
                "content_block_stop",
                json!({"type": "content_block_stop", "index": 0}),
            ),
            (
                "message_delta",
                json!({"type": "message_delta",
                       "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                       "usage": {"output_tokens": 0}}),
            ),
            ("message_stop", json!({"type": "message_stop"})),
        ];
        events
            .iter()
            .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
            .collect::<String>()
            .into_bytes()
    } else {
        serde_json::to_vec(&message).unwrap_or_default()
    };
    SyntheticResponse {
        streaming,
        message,
        body,
        marker: ah_domain_types::monitor_bootstrap::SYNTHESIZED_MONITOR_BOOTSTRAP,
    }
}

/// A text-only OpenAI Responses reply: an SSE stream when the request streams
/// (Codex always does), a JSON response object otherwise. The event grammar is
/// <https://platform.openai.com/docs/api-reference/responses-streaming>: the
/// stream ends with `response.completed`, whose `response` carries the `id`
/// and `usage` Codex reads (zero here: nothing reached a provider), and the
/// message reaches Codex's history through `response.output_item.done`.
pub fn synthesize_responses_text_turn(payload: &Value, text: &str) -> SyntheticResponse {
    let model = payload.get("model").and_then(Value::as_str).unwrap_or("unknown");
    let response_id = format!("resp_ahfeed_{}", uuid::Uuid::new_v4().simple());
    let item_id = format!("msg_ahfeed_{}", uuid::Uuid::new_v4().simple());
    let part = json!({"type": "output_text", "text": text, "annotations": []});
    let item = json!({
        "id": item_id, "type": "message", "status": "completed", "role": "assistant",
        "content": [part]
    });
    let usage = json!({
        "input_tokens": 0,
        "input_tokens_details": {"cached_tokens": 0},
        "output_tokens": 0,
        "output_tokens_details": {"reasoning_tokens": 0},
        "total_tokens": 0
    });
    let response = |status: &str, output: Value, usage: Value| {
        json!({
            "id": response_id, "object": "response", "created_at": now_ms() / 1000,
            "status": status, "model": model, "output": output, "usage": usage
        })
    };
    let message = response("completed", json!([item]), usage.clone());
    let streaming = payload.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let body = if streaming {
        let in_progress_item = json!({
            "id": item_id, "type": "message", "status": "in_progress", "role": "assistant",
            "content": []
        });
        let events = [
            json!({"type": "response.created",
                   "response": response("in_progress", json!([]), Value::Null)}),
            json!({"type": "response.output_item.added", "output_index": 0,
                   "item": in_progress_item}),
            json!({"type": "response.content_part.added", "item_id": item_id,
                   "output_index": 0, "content_index": 0,
                   "part": {"type": "output_text", "text": "", "annotations": []}}),
            json!({"type": "response.output_text.delta", "item_id": item_id,
                   "output_index": 0, "content_index": 0, "delta": text}),
            json!({"type": "response.output_text.done", "item_id": item_id,
                   "output_index": 0, "content_index": 0, "text": text}),
            json!({"type": "response.content_part.done", "item_id": item_id,
                   "output_index": 0, "content_index": 0, "part": part}),
            json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
            json!({"type": "response.completed", "response": message}),
        ];
        events
            .iter()
            .enumerate()
            .map(|(sequence, event)| {
                let mut event = event.clone();
                event["sequence_number"] = json!(sequence);
                format!(
                    "event: {}\ndata: {event}\n\n",
                    event["type"].as_str().unwrap_or("")
                )
            })
            .collect::<String>()
            .into_bytes()
    } else {
        serde_json::to_vec(&message).unwrap_or_default()
    };
    SyntheticResponse {
        streaming,
        message,
        body,
        marker: ah_domain_types::monitor_bootstrap::SYNTHESIZED_MONITOR_BOOTSTRAP,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage(marker: &str) -> FeedStage {
        FeedStage {
            marker: marker.into(),
            warm: false,
            upstream: String::new(),
            ledger: None,
            ledger_path: None,
            ledger_bodies: false,
        }
    }

    #[test]
    fn only_the_last_user_message_is_read_for_the_marker() {
        let stage = stage("MANAGER-JOURNAL-ENTRY");
        let fed = json!({"messages": [
            {"role": "user", "content": [{"type": "text", "text": "MANAGER-JOURNAL-ENTRY 01"}]}
        ]});
        assert!(stage.is_feed_turn(FeedWire::Messages, &fed));
        let fork = json!({"messages": [
            {"role": "user", "content": "MANAGER-JOURNAL-ENTRY 01"},
            {"role": "assistant", "content": [{"type": "text", "text": FEED_REPLY_TEXT}]},
            {"role": "user", "content": [{"type": "text", "text": "Which task is blocked?"}]}
        ]});
        assert!(!stage.is_feed_turn(FeedWire::Messages, &fork));
        let tool_result = json!({"messages": [
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t",
                                          "content": "MANAGER-JOURNAL-ENTRY"}]}
        ]});
        assert!(!stage.is_feed_turn(FeedWire::Messages, &tool_result));
        let first_turn = json!({"messages": [
            {"role": "user", "content": [{"type": "text", "text": "MANAGER-JOURNAL-ENTRY 01"}]},
            {"role": "system", "content": [{"type": "text", "text": "# Environment"}]}
        ]});
        assert!(stage.is_feed_turn(FeedWire::Messages, &first_turn));
    }

    /// The Responses rule, on the item shapes Codex 0.167 sends: developer
    /// and user context messages first, the turn's user message last.
    #[test]
    fn only_the_last_responses_user_item_is_read_for_the_marker() {
        let stage = stage("MANAGER-JOURNAL-ENTRY");
        let user = |text: &str| {
            json!({"type": "message", "role": "user",
                   "content": [{"type": "input_text", "text": text}]})
        };
        let developer = json!({"type": "message", "role": "developer",
                               "content": [{"type": "input_text", "text": "<permissions>"}]});
        let reply = json!({"type": "message", "role": "assistant",
                           "content": [{"type": "output_text", "text": FEED_REPLY_TEXT}]});
        let fed = json!({"input": [developer, user("<environment_context>"),
                                   user("MANAGER-JOURNAL-ENTRY 01")]});
        assert!(stage.is_feed_turn(FeedWire::Responses, &fed));
        let trailing_developer = json!({"input": [user("MANAGER-JOURNAL-ENTRY 01"), developer]});
        assert!(stage.is_feed_turn(FeedWire::Responses, &trailing_developer));
        let shorthand = json!({"input": [{"role": "user", "content": "MANAGER-JOURNAL-ENTRY 02"}]});
        assert!(stage.is_feed_turn(FeedWire::Responses, &shorthand));
        let fork = json!({"input": [user("MANAGER-JOURNAL-ENTRY 01"), reply,
                                    user("Which task is blocked?")]});
        assert!(!stage.is_feed_turn(FeedWire::Responses, &fork));
        let tool_output = json!({"input": [user("MANAGER-JOURNAL-ENTRY 01"),
            {"type": "function_call", "call_id": "c", "name": "shell", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "c", "output": "MANAGER-JOURNAL-ENTRY"}]});
        assert!(!stage.is_feed_turn(FeedWire::Responses, &tool_output));
        // A Messages body read as Responses, and the reverse, is never a feed.
        let messages =
            json!({"messages": [{"role": "user", "content": "MANAGER-JOURNAL-ENTRY 01"}]});
        assert!(!stage.is_feed_turn(FeedWire::Responses, &messages));
        assert!(!stage.is_feed_turn(FeedWire::Messages, &fed));
    }

    #[test]
    fn feed_wire_follows_the_endpoint() {
        assert_eq!(
            feed_wire("POST", "/v1/messages?beta=true"),
            Some(FeedWire::Messages)
        );
        assert_eq!(
            feed_wire("POST", "/v1/responses"),
            Some(FeedWire::Responses)
        );
        assert_eq!(
            feed_wire("post", "/backend-api/codex/responses"),
            Some(FeedWire::Responses)
        );
        assert_eq!(feed_wire("POST", "/v1/messages/count_tokens"), None);
        assert_eq!(feed_wire("GET", "/backend-api/codex/responses"), None);
        assert_eq!(feed_wire("POST", "/backend-api/codex/models"), None);
    }

    /// The stream is the Responses grammar: every event's `type` matches its
    /// SSE event name, sequence numbers count from 0, the text arrives once as
    /// a delta, and `response.completed` carries an id and zero usage.
    #[test]
    fn the_responses_stream_assembles_to_the_fixed_text() {
        let reply = synthesize_responses_text_turn(
            &json!({"model": "gpt-5.5", "stream": true}),
            FEED_REPLY_TEXT,
        );
        assert_eq!(reply.content_type(), "text/event-stream");
        let text = String::from_utf8(reply.body).unwrap();
        let events: Vec<(String, Value)> = text
            .split("\n\n")
            .filter(|chunk| !chunk.is_empty())
            .map(|chunk| {
                let (name, data) = chunk.split_once('\n').unwrap();
                let data: Value =
                    serde_json::from_str(data.strip_prefix("data: ").unwrap()).unwrap();
                (name.strip_prefix("event: ").unwrap().to_string(), data)
            })
            .collect();
        for (index, (name, data)) in events.iter().enumerate() {
            assert_eq!(data["type"], name.as_str());
            assert_eq!(data["sequence_number"], index);
        }
        let names: Vec<&str> = events.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names.first(), Some(&"response.created"));
        assert_eq!(names.last(), Some(&"response.completed"));
        let deltas: String = events
            .iter()
            .filter(|(name, _)| name == "response.output_text.delta")
            .map(|(_, data)| data["delta"].as_str().unwrap())
            .collect();
        assert_eq!(deltas, FEED_REPLY_TEXT);
        let done = &events.iter().find(|(name, _)| name == "response.output_item.done").unwrap().1;
        assert_eq!(done["item"]["content"][0]["text"], FEED_REPLY_TEXT);
        let completed = &events.last().unwrap().1["response"];
        assert!(completed["id"].as_str().unwrap().starts_with("resp_ahfeed_"));
        assert_eq!(completed["usage"]["input_tokens"], 0);
        assert_eq!(completed["model"], "gpt-5.5");
        assert_eq!(reply.message["status"], "completed");
    }

    #[test]
    fn the_streamed_reply_assembles_to_the_fixed_text() {
        let reply = synthesize_text_turn(&json!({"model": "m", "stream": true}), FEED_REPLY_TEXT);
        let text = String::from_utf8(reply.body).unwrap();
        assert!(text.starts_with("event: message_start\n"));
        assert!(text.contains(r#""text":"Noted.""#));
        assert!(text.ends_with("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"));
        assert_eq!(reply.message["stop_reason"], "end_turn");
    }

    #[test]
    fn no_credential_or_hop_header_is_marked_for_dropping_wrongly() {
        assert!(copied_header("authorization"));
        assert!(copied_header("anthropic-beta"));
        assert!(!copied_header("Host"));
        assert!(!copied_header(":authority"));
        assert!(!copied_header("Accept-Encoding"));
    }
}
