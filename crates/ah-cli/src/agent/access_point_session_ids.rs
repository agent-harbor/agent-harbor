// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session ids of one ACP adapter process behind the access point.
//!
//! The access point answers a client's `session/new` with a session id of its
//! own, unique across every adapter it pools, and the adapter answers the
//! forwarded `session/new` with the id **it** chose. ACP lets the agent choose:
//! `NewSessionResponse.sessionId` is "Unique identifier for the created
//! session" and the agent returns it
//! (<https://agentclientprotocol.com/protocol/session-setup#creating-a-session>,
//! `NewSessionResponse` in
//! <https://agentclientprotocol.com/protocol/schema#newsessionresponse>). The
//! access point still passes its own id in `params._meta.sessionId`, and an
//! adapter may adopt it (Agent Harbor's `mock-agent` does); one that ignores
//! it (`claude-agent-acp` mints a `randomUUID()`) is equally conforming.
//!
//! [`AdapterSessionIds`] is the per-adapter, bidirectional map between the
//! two, learnt from the adapter's `session/new` result. The access point
//! translates every `params.sessionId` it forwards to the adapter with
//! [`AdapterSessionIds::to_adapter`], and every `params.sessionId` /
//! `result.sessionId` the adapter sends with [`AdapterSessionIds::to_client`]
//! (`specs/ACP.md` § "Session ids"). When the adapter adopted the access
//! point's id the two are equal and the translation is the identity.
//!
//! The map is recorded by the adapter's message router as it reads the
//! `session/new` response, before it reads the adapter's next line, so a
//! notification that follows the response at once (`claude-agent-acp`
//! announces its commands right after it) already finds its session.

use std::collections::HashMap;

use serde_json::{Value, json};

/// The bidirectional map between the client-facing session ids of one adapter
/// process and the adapter's own ids, and the `session/new` requests whose
/// answer will add to it.
#[derive(Debug, Default)]
pub(crate) struct AdapterSessionIds {
    /// The adapter-facing request id of a forwarded `session/new` → the
    /// client-facing session id the access point created for it.
    pending: HashMap<String, String>,
    /// Client-facing session id → the adapter's own session id.
    to_adapter: HashMap<String, String>,
    /// The adapter's own session id → the client-facing session id.
    to_client: HashMap<String, String>,
}

impl AdapterSessionIds {
    /// Expect the adapter's answer to the `session/new` forwarded with the
    /// request id `request_id`, for the client-facing session `client_id`.
    pub(crate) fn expect_session_new(&mut self, request_id: &str, client_id: &str) {
        self.pending.insert(request_id.to_string(), client_id.to_string());
    }

    /// Learn the adapter's id from its answer `response` to a `session/new`
    /// this map expects (by the answer's `id`). Returns the
    /// `(client id, adapter id)` pair recorded, or `None` when `response`
    /// answers no expected `session/new` or carries no `result.sessionId` (a
    /// failed `session/new`, whose expectation is dropped all the same).
    pub(crate) fn record_session_new_response(
        &mut self,
        response: &Value,
    ) -> Option<(String, String)> {
        let request_id = response.get("id").and_then(json_rpc_id_key)?;
        let client_id = self.pending.remove(&request_id)?;
        let adapter_id = response
            .get("result")
            .and_then(|result| result.get("sessionId"))
            .and_then(Value::as_str)?
            .to_string();
        // A client id is mapped once; a stale reverse entry would route the
        // adapter's messages for a reused id to the wrong session.
        if let Some(previous) = self.to_adapter.insert(client_id.clone(), adapter_id.clone()) {
            self.to_client.remove(&previous);
        }
        self.to_client.insert(adapter_id.clone(), client_id.clone());
        Some((client_id, adapter_id))
    }

    /// The adapter's id of the client-facing session `client_id`, if known.
    pub(crate) fn to_adapter(&self, client_id: &str) -> Option<&str> {
        self.to_adapter.get(client_id).map(String::as_str)
    }

    /// The client-facing id of the adapter's session `adapter_id`, if known.
    pub(crate) fn to_client(&self, adapter_id: &str) -> Option<&str> {
        self.to_client.get(adapter_id).map(String::as_str)
    }

    /// Forget the client-facing session `client_id` and the adapter id it maps
    /// to, when the session leaves the adapter.
    pub(crate) fn forget(&mut self, client_id: &str) {
        if let Some(adapter_id) = self.to_adapter.remove(client_id) {
            self.to_client.remove(&adapter_id);
        }
        self.pending.retain(|_, pending_client| pending_client != client_id);
    }

    /// Rewrite the session id of a message the client sends to the adapter
    /// (`params.sessionId` of `session/prompt`, `session/cancel`,
    /// `session/set_mode`, … and of anything else session-scoped) to the
    /// adapter's id. Returns whether the message changed.
    pub(crate) fn rewrite_to_adapter(&self, message: &mut Value) -> bool {
        rewrite_session_ids(message, |id| self.to_adapter(id))
    }

    /// Rewrite the session id of a message the adapter sends to the client
    /// (`params.sessionId` of `session/update`, `session/request_permission`,
    /// `fs/*`, `terminal/*`, …, and `result.sessionId` of a response) to the
    /// client-facing id. Returns whether the message changed.
    pub(crate) fn rewrite_to_client(&self, message: &mut Value) -> bool {
        rewrite_session_ids(message, |id| self.to_client(id))
    }
}

/// Replace `params.sessionId` and `result.sessionId` of `message` by
/// `translate` of them, where it knows one that differs. Returns whether
/// `message` changed.
fn rewrite_session_ids<'a>(
    message: &mut Value,
    translate: impl Fn(&str) -> Option<&'a str>,
) -> bool {
    let mut changed = false;
    for member in ["params", "result"] {
        let Some(slot) = message.get_mut(member).and_then(|object| object.get_mut("sessionId"))
        else {
            continue;
        };
        let Some(translated) = slot.as_str().and_then(&translate) else {
            continue;
        };
        if slot.as_str() != Some(translated) {
            *slot = json!(translated);
            changed = true;
        }
    }
    changed
}

/// The key a JSON-RPC id is tracked by: a string as is, a number as its
/// decimal text (`ah_agents::pending_request` keys requests the same way).
fn json_rpc_id_key(id: &Value) -> Option<String> {
    match id {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_new_answer(request_id: &str, session_id: &str) -> Value {
        json!({"jsonrpc": "2.0", "id": request_id, "result": {"sessionId": session_id}})
    }

    #[test]
    fn an_adapter_that_chooses_its_own_id_is_mapped_both_ways() {
        let mut ids = AdapterSessionIds::default();
        ids.expect_session_new("req-1", "client-a");
        assert_eq!(
            ids.record_session_new_response(&session_new_answer("req-1", "adapter-a")),
            Some(("client-a".to_string(), "adapter-a".to_string()))
        );

        let mut prompt = json!({"jsonrpc": "2.0", "id": "x", "method": "session/prompt",
            "params": {"sessionId": "client-a", "prompt": []}});
        assert!(ids.rewrite_to_adapter(&mut prompt));
        assert_eq!(prompt["params"]["sessionId"], "adapter-a");

        let mut update = json!({"jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": "adapter-a", "update": {}}});
        assert!(ids.rewrite_to_client(&mut update));
        assert_eq!(update["params"]["sessionId"], "client-a");

        let mut answer = json!({"jsonrpc": "2.0", "id": 4, "result": {"sessionId": "adapter-a"}});
        assert!(ids.rewrite_to_client(&mut answer));
        assert_eq!(answer["result"]["sessionId"], "client-a");
    }

    #[test]
    fn an_adapter_that_adopts_the_injected_id_is_left_unchanged() {
        let mut ids = AdapterSessionIds::default();
        ids.expect_session_new("req-1", "same");
        ids.record_session_new_response(&session_new_answer("req-1", "same"));
        let mut update = json!({"method": "session/update", "params": {"sessionId": "same"}});
        assert!(!ids.rewrite_to_client(&mut update));
        assert!(!ids.rewrite_to_adapter(&mut update));
        assert_eq!(update["params"]["sessionId"], "same");
        assert_eq!(ids.to_client("same"), Some("same"));
    }

    #[test]
    fn only_an_expected_session_new_answer_is_learnt() {
        let mut ids = AdapterSessionIds::default();
        ids.expect_session_new("req-1", "client-a");
        // Another request's answer that happens to carry a session id.
        assert_eq!(
            ids.record_session_new_response(&session_new_answer("req-2", "adapter-x")),
            None
        );
        assert_eq!(ids.to_client("adapter-x"), None);
        // A failed session/new drops the expectation and maps nothing.
        let failed = json!({"jsonrpc": "2.0", "id": "req-1", "error": {"code": -1}});
        assert_eq!(ids.record_session_new_response(&failed), None);
        assert_eq!(
            ids.record_session_new_response(&session_new_answer("req-1", "late")),
            None
        );
        assert_eq!(ids.to_adapter("client-a"), None);
    }

    #[test]
    fn numeric_request_ids_are_matched() {
        let mut ids = AdapterSessionIds::default();
        ids.expect_session_new("7", "client-a");
        let answer = json!({"jsonrpc": "2.0", "id": 7, "result": {"sessionId": "adapter-a"}});
        assert!(ids.record_session_new_response(&answer).is_some());
    }

    #[test]
    fn two_sessions_of_one_adapter_stay_apart_and_are_forgotten_singly() {
        let mut ids = AdapterSessionIds::default();
        ids.expect_session_new("r1", "client-a");
        ids.expect_session_new("r2", "client-b");
        ids.record_session_new_response(&session_new_answer("r2", "adapter-b"));
        ids.record_session_new_response(&session_new_answer("r1", "adapter-a"));
        assert_eq!(ids.to_client("adapter-a"), Some("client-a"));
        assert_eq!(ids.to_client("adapter-b"), Some("client-b"));

        ids.forget("client-a");
        assert_eq!(ids.to_client("adapter-a"), None);
        assert_eq!(ids.to_adapter("client-a"), None);
        assert_eq!(ids.to_client("adapter-b"), Some("client-b"));
    }

    #[test]
    fn unknown_ids_and_messages_without_one_pass_through() {
        let ids = AdapterSessionIds::default();
        let mut message = json!({"method": "session/update", "params": {"sessionId": "who"}});
        assert!(!ids.rewrite_to_client(&mut message));
        assert_eq!(message["params"]["sessionId"], "who");
        let mut response = json!({"id": 1, "result": {"stopReason": "end_turn"}});
        assert!(!ids.rewrite_to_adapter(&mut response));
        let mut not_object = json!({"params": "x"});
        assert!(!ids.rewrite_to_client(&mut not_object));
    }
}
