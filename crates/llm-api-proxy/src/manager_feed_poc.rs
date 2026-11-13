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
        })
    }

    /// Whether `payload` is a feed turn: the text of its last message, which
    /// must be a user message, contains the marker.
    pub fn is_feed_turn(&self, payload: &Value) -> bool {
        last_user_text(payload).is_some_and(|text| text.contains(&self.marker))
    }

    /// Answer a feed turn. With warming on, the request first goes upstream
    /// with `max_tokens: 1` to the configured upstream origin plus `target`.
    pub async fn answer(
        &self,
        target: &str,
        headers: &[(String, String)],
        payload: &Value,
    ) -> SyntheticResponse {
        let mut record = json!({
            "kind": "manager_feed_turn",
            "origin": "agent_harbor_synthesized",
            "reply": FEED_REPLY_TEXT,
            "warm": self.warm,
            "at_ms": now_ms(),
        });
        if self.warm {
            let warmed = warm_upstream(&self.upstream, target, headers, payload).await;
            record["warm_call"] = warmed;
        }
        self.append(&record);
        synthesize_text_turn(payload, FEED_REPLY_TEXT)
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
        }
    }

    #[test]
    fn only_the_last_user_message_is_read_for_the_marker() {
        let stage = stage("MANAGER-JOURNAL-ENTRY");
        let fed = json!({"messages": [
            {"role": "user", "content": [{"type": "text", "text": "MANAGER-JOURNAL-ENTRY 01"}]}
        ]});
        assert!(stage.is_feed_turn(&fed));
        let fork = json!({"messages": [
            {"role": "user", "content": "MANAGER-JOURNAL-ENTRY 01"},
            {"role": "assistant", "content": [{"type": "text", "text": FEED_REPLY_TEXT}]},
            {"role": "user", "content": [{"type": "text", "text": "Which task is blocked?"}]}
        ]});
        assert!(!stage.is_feed_turn(&fork));
        let tool_result = json!({"messages": [
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t",
                                          "content": "MANAGER-JOURNAL-ENTRY"}]}
        ]});
        assert!(!stage.is_feed_turn(&tool_result));
        let first_turn = json!({"messages": [
            {"role": "user", "content": [{"type": "text", "text": "MANAGER-JOURNAL-ENTRY 01"}]},
            {"role": "system", "content": [{"type": "text", "text": "# Environment"}]}
        ]});
        assert!(stage.is_feed_turn(&first_turn));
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
