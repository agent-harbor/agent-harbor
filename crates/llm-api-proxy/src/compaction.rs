// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recognising a **remote** context compaction on the wire (Enabled Practices
//! EP16).
//!
//! Compaction is a client-side operation on a client's own context, and most
//! agents perform it as an ordinary summarisation request the proxy cannot tell
//! from a turn. Codex is the exception: with a provider that supports remote
//! compaction (OpenAI's, or Azure's Responses endpoint) it asks the provider to
//! compact, and that request is recognisable. The proxy can therefore observe
//! such a compaction — never initiate or aim it, and never see the substrate's
//! instructions in it, because a remote compaction does not read Codex's
//! `compact_prompt` (`specs/Persistent-Agents.md` § "Bounding an Accumulating
//! Agent: Compaction").
//!
//! Codex 0.154.0 (`codex-rs/core/src/tasks/compact.rs` and
//! `codex-rs/core/src/session/turn.rs` in the Codex source) has two remote
//! protocols, chosen by its `remote_compaction_v2` feature (stable and on by
//! default in 0.154.0):
//!
//! - **v2**: an ordinary streamed `POST /responses` whose `input` ends with a
//!   `{"type": "compaction_trigger"}` item; the provider answers with one
//!   `compaction` output item (`codex-rs/core/src/compact_remote_v2*.rs`).
//! - **v1**: a unary `POST /responses/compact` answered with
//!   `{"output": [<response items>]}` (`codex-rs/codex-api/src/endpoint/compact.rs`).
//!
//! Both answers carry the compacted context as an opaque `compaction` item
//! (`encrypted_content`), which Codex sends back as input on every later turn.

use serde::Serialize;
use serde_json::Value;

/// The internal header the scenario test server stamps on a request it
/// received on the `/responses/compact` route, so the scenario player (which
/// sees a payload and selected headers, not the path) can tell the v1 remote
/// compaction endpoint from an ordinary Responses request. Never forwarded to a
/// provider.
pub const REQUEST_ENDPOINT_HEADER: &str = "x-ah-llm-endpoint";

/// The OpenAI Responses compaction endpoint, as the test server mounts it.
pub const RESPONSES_COMPACT_PATH: &str = "/v1/responses/compact";

/// The input item type that asks a Responses provider to compact (v2).
pub const COMPACTION_TRIGGER_ITEM: &str = "compaction_trigger";

/// The output item type a provider answers a remote compaction with.
pub const COMPACTION_ITEM: &str = "compaction";

/// Which remote compaction protocol a request uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteCompaction {
    /// v1: `POST /responses/compact`.
    CompactEndpoint,
    /// v2: a Responses request whose input carries a `compaction_trigger`.
    CompactionTrigger,
}

impl RemoteCompaction {
    /// The stable label recorded in request logs and captures.
    pub fn label(self) -> &'static str {
        match self {
            Self::CompactEndpoint => "responses_compact",
            Self::CompactionTrigger => "compaction_trigger",
        }
    }
}

/// Whether `path` (query string allowed) is a Responses compaction endpoint:
/// `/v1/responses/compact`, a host-only `/responses/compact`, or ChatGPT's
/// `/backend-api/codex/responses/compact`.
pub fn is_responses_compact_path(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    path.ends_with("/responses/compact")
}

/// Whether a Responses request body asks for a v2 remote compaction: its
/// `input` (or a WebSocket frame's `response.input`) carries a
/// `compaction_trigger` item.
pub fn input_has_compaction_trigger(body: &Value) -> bool {
    let input = body
        .get("input")
        .or_else(|| body.get("response").and_then(|response| response.get("input")));
    input.and_then(Value::as_array).is_some_and(|items| {
        items
            .iter()
            .any(|item| item.get("type").and_then(Value::as_str) == Some(COMPACTION_TRIGGER_ITEM))
    })
}

/// The remote compaction a request performs, from its path (when known) and
/// body. `None` for every ordinary request, including a LOCAL compaction, which
/// is an ordinary summarisation request on the wire.
pub fn remote_compaction(path: Option<&str>, body: &Value) -> Option<RemoteCompaction> {
    if path.is_some_and(is_responses_compact_path) {
        return Some(RemoteCompaction::CompactEndpoint);
    }
    input_has_compaction_trigger(body).then_some(RemoteCompaction::CompactionTrigger)
}

/// The `compaction` output item a mock provider answers a remote compaction
/// with: `encrypted_content` is opaque to the client, so the scripted text is
/// carried verbatim and comes back in the client's next request.
pub fn compaction_output_item(item_id: &str, encrypted_content: &str) -> Value {
    serde_json::json!({
        "type": COMPACTION_ITEM,
        "id": item_id,
        "encrypted_content": encrypted_content,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compact_endpoint_paths_are_recognised() {
        for path in [
            "/v1/responses/compact",
            "/responses/compact",
            "/backend-api/codex/responses/compact",
            "/v1/responses/compact?x=1",
        ] {
            assert!(is_responses_compact_path(path), "{path}");
            assert_eq!(
                remote_compaction(Some(path), &json!({})),
                Some(RemoteCompaction::CompactEndpoint)
            );
        }
        for path in ["/v1/responses", "/v1/responses/abc/events", "/v1/messages"] {
            assert!(!is_responses_compact_path(path), "{path}");
        }
    }

    #[test]
    fn a_compaction_trigger_item_is_a_v2_remote_compaction() {
        let body = json!({"input": [
            {"type": "message", "role": "user", "content": []},
            {"type": "compaction_trigger"}
        ]});
        assert_eq!(
            remote_compaction(Some("/v1/responses"), &body),
            Some(RemoteCompaction::CompactionTrigger)
        );
        let frame = json!({"type": "response.create", "response": {"input": [{"type": "compaction_trigger"}]}});
        assert!(input_has_compaction_trigger(&frame));
    }

    #[test]
    fn an_ordinary_request_and_an_echoed_compaction_item_are_not_compactions() {
        // The turn AFTER a remote compaction carries the `compaction` item back
        // as input; that is the compacted context, not a new compaction.
        let body = json!({"input": [
            {"type": "compaction", "encrypted_content": "SUMMARY"},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "next"}]}
        ]});
        assert_eq!(remote_compaction(Some("/v1/responses"), &body), None);
        assert_eq!(remote_compaction(None, &json!({"messages": []})), None);
    }
}
