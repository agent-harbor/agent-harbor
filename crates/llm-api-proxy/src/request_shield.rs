// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Outbound Secret Shielding — request-path tokenization (milestone M1).
//!
//! This module implements the **request path** of the tokenization engine
//! described in `specs/Public/Outbound-Secret-Shielding.md`
//! ("Tokenization engine → Request path"): exact occurrences of known secret
//! values are replaced with their stable placeholder *before* the request is
//! relayed upstream, so the provider never sees a real secret value.
//!
//! Matching is multi-pattern exact-match via [`aho_corasick`] over every string
//! leaf of the already-parsed provider request body — the same parsed JSON the
//! MITM uses for request capture (see `specs/Public/LLM-Request-Capture.md`).
//! Because Anthropic Messages, OpenAI Responses / Chat Completions, and Gemini
//! all carry their prompt text, message content, tool-result content, and
//! tool-call inputs as JSON string values, a recursive string-leaf walk shields
//! all three provider shapes uniformly without re-implementing per-provider
//! parsers. Tokenization is known-value-only here; the pattern/entropy backstop
//! is M3.
//!
//! The transform is **stable**: a given secret always maps to the same
//! placeholder (from [`PlaceholderMap`]), preserving Anthropic prompt-cache
//! prefixes across turns. Replacement is non-overlapping and leftmost-longest so
//! a secret that is a substring of another secret does not corrupt the longer
//! one's placeholder.

use aho_corasick::{AhoCorasick, MatchKind};

use crate::secret_shielding::ResolvedSecrets;

/// Direction in which secret shielding acted on a body. M1 only emits the
/// request direction (real→placeholder); the response direction
/// (placeholder→real) is M2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShieldDirection {
    /// Outbound request: real secret values replaced with placeholders before
    /// relay upstream.
    Request,
    /// Inbound response: placeholders restored to real values (M2).
    Response,
}

impl ShieldDirection {
    /// Stable lowercase wire name for events/audit.
    pub fn as_str(self) -> &'static str {
        match self {
            ShieldDirection::Request => "request",
            ShieldDirection::Response => "response",
        }
    }
}

/// `SecretShielded` observability event for one shielded body.
///
/// Carries the neutral placeholder (the secret's stable, non-sensitive name —
/// **never** the real value) and the occurrence count, per
/// `specs/Public/AHR-Event-Fusion.md` → *Outbound Secret Shielding Events*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretShieldedEvent {
    /// Session identifier (the proxy uses the origin host as the session key).
    pub session_id: String,
    /// Neutral placeholder token standing in for the secret. Safe to record.
    pub secret_name: String,
    /// Number of occurrences replaced in this body.
    pub occurrences: usize,
    /// Direction the shielding acted in.
    pub direction: ShieldDirection,
}

/// Outcome of shielding a single outbound request body.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShieldOutcome {
    /// Per-secret occurrence counts: `(placeholder, occurrences)` for every
    /// known value that was replaced at least once. The real secret value is
    /// intentionally **not** carried here (only the neutral placeholder), so the
    /// outcome is safe to surface in events/audit.
    pub replacements: Vec<(String, usize)>,
}

impl ShieldOutcome {
    /// Total number of secret occurrences replaced across all values.
    pub fn total_occurrences(&self) -> usize {
        self.replacements.iter().map(|(_, n)| *n).sum()
    }

    /// True when nothing was replaced.
    pub fn is_empty(&self) -> bool {
        self.replacements.is_empty()
    }

    /// Build one [`SecretShieldedEvent`] per replaced secret for the given
    /// session and direction.
    pub fn events(&self, session_id: &str, direction: ShieldDirection) -> Vec<SecretShieldedEvent> {
        self.replacements
            .iter()
            .map(|(placeholder, occurrences)| SecretShieldedEvent {
                session_id: session_id.to_string(),
                secret_name: placeholder.clone(),
                occurrences: *occurrences,
                direction,
            })
            .collect()
    }
}

/// A compiled request-path shielder for one session.
///
/// Built once from the session's [`ResolvedSecrets`]; the Aho-Corasick
/// automaton and the value→placeholder pairing are reused for every outbound
/// request on the session.
#[derive(Debug, Clone)]
pub struct RequestShielder {
    automaton: Option<AhoCorasick>,
    /// Replacement placeholder for each pattern, indexed in parallel with the
    /// automaton's pattern ids (i.e. the order values were added).
    placeholders: Vec<String>,
}

impl RequestShielder {
    /// Build a shielder from the resolved secret set.
    ///
    /// Returns a no-op shielder (matches nothing) when there are no known values
    /// or every value is empty.
    pub fn from_resolved(resolved: &ResolvedSecrets) -> Self {
        // Deduplicate values (defensive: load_known_values already dedups) and
        // pair each with the stable placeholder pre-assigned in M0.
        let mut values: Vec<String> = Vec::new();
        let mut placeholders: Vec<String> = Vec::new();
        for kv in resolved.known_values() {
            if kv.value.is_empty() {
                continue;
            }
            if values.iter().any(|v| v == &kv.value) {
                continue;
            }
            let Some(placeholder) = resolved.placeholders().get_placeholder(&kv.value) else {
                continue;
            };
            values.push(kv.value.clone());
            placeholders.push(placeholder.to_string());
        }

        let automaton = if values.is_empty() {
            None
        } else {
            // Leftmost-longest, non-overlapping: when one secret is a substring
            // of another, the longer match wins and overlapping replacements
            // cannot corrupt an emitted placeholder.
            AhoCorasick::builder()
                .match_kind(MatchKind::LeftmostLongest)
                .build(&values)
                .ok()
        };

        Self {
            automaton,
            placeholders,
        }
    }

    /// True when this shielder would never replace anything.
    pub fn is_noop(&self) -> bool {
        self.automaton.is_none()
    }

    /// Replace every exact occurrence of a known value in `text` with its
    /// placeholder, accumulating per-placeholder occurrence counts into `counts`.
    ///
    /// `counts` is indexed in parallel with [`Self::placeholders`].
    fn shield_str_into(&self, text: &str, counts: &mut [usize]) -> Option<String> {
        let automaton = self.automaton.as_ref()?;
        let mut result: Option<String> = None;
        let mut last_end = 0usize;
        for m in automaton.find_iter(text) {
            let pat = m.pattern().as_usize();
            counts[pat] += 1;
            let out = result.get_or_insert_with(String::new);
            out.push_str(&text[last_end..m.start()]);
            out.push_str(&self.placeholders[pat]);
            last_end = m.end();
        }
        if let Some(out) = result.as_mut() {
            out.push_str(&text[last_end..]);
        }
        result
    }

    /// Recursively shield every string leaf of `value` in place.
    fn shield_value(&self, value: &mut serde_json::Value, counts: &mut [usize]) {
        match value {
            serde_json::Value::String(s) => {
                if let Some(replaced) = self.shield_str_into(s, counts) {
                    *s = replaced;
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    self.shield_value(item, counts);
                }
            }
            serde_json::Value::Object(map) => {
                for (_k, v) in map.iter_mut() {
                    self.shield_value(v, counts);
                }
            }
            _ => {}
        }
    }

    /// Shield a parsed provider request body in place, replacing every exact
    /// occurrence of a known secret value (in the system prompt, messages,
    /// tool-result content, and tool-call inputs — i.e. every JSON string leaf)
    /// with its stable placeholder.
    ///
    /// Returns the per-secret occurrence counts (placeholder + count), never the
    /// real value.
    pub fn shield_json(&self, body: &mut serde_json::Value) -> ShieldOutcome {
        if self.is_noop() {
            return ShieldOutcome::default();
        }
        let mut counts = vec![0usize; self.placeholders.len()];
        self.shield_value(body, &mut counts);
        let replacements = self
            .placeholders
            .iter()
            .zip(counts.iter())
            .filter(|(_, n)| **n > 0)
            .map(|(p, n)| (p.clone(), *n))
            .collect();
        ShieldOutcome { replacements }
    }

    /// Shield a raw request body's bytes: parse as JSON, tokenize known values
    /// across all string leaves, and return the re-serialized bytes plus the
    /// occurrence counts.
    ///
    /// When the body is not JSON (unknown/unparseable content), the body is
    /// returned unchanged with an empty outcome — the request-path transform
    /// operates on the *parsed* provider body (M1). `strict`-mode fail-closed
    /// handling for unscannable bodies is M3.
    pub fn shield_body_bytes(&self, body: &[u8]) -> (Vec<u8>, ShieldOutcome) {
        if self.is_noop() || body.is_empty() {
            return (body.to_vec(), ShieldOutcome::default());
        }
        let Ok(mut json) = serde_json::from_slice::<serde_json::Value>(body) else {
            return (body.to_vec(), ShieldOutcome::default());
        };
        let outcome = self.shield_json(&mut json);
        if outcome.is_empty() {
            return (body.to_vec(), outcome);
        }
        match serde_json::to_vec(&json) {
            Ok(bytes) => (bytes, outcome),
            // Re-serialization should never fail for a value we just parsed; on
            // the off chance it does, forward the original body unchanged rather
            // than dropping the request.
            Err(_) => (body.to_vec(), ShieldOutcome::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::secret_shielding::{
        SecretShieldMode, SecretShieldingConfig, SecretSource,
    };

    fn resolved_with_values(values: &[&str]) -> ResolvedSecrets {
        let config = SecretShieldingConfig {
            mode: Some(SecretShieldMode::On),
            patterns: None,
            secrets: vec![SecretSource {
                values: values.iter().map(|v| v.to_string()).collect(),
                min_length: Some(4),
                ..Default::default()
            }],
        };
        ResolvedSecrets::resolve(&config)
    }

    /// All scanned request fields (system prompt, message content, tool-result
    /// content, tool-call inputs) have their known secret values replaced with
    /// the stable placeholder before relay; the placeholder matches the
    /// session's pre-assigned token and counts are reported.
    #[test]
    fn test_request_tokenization_replaces_known_values() {
        let secret_a = "supersecret-db-password-1234";
        let secret_b = "sk-live-AAAA1111BBBB2222CCCC";
        let resolved = resolved_with_values(&[secret_a, secret_b]);
        let token_a = resolved.placeholders().get_placeholder(secret_a).unwrap().to_string();
        let token_b = resolved.placeholders().get_placeholder(secret_b).unwrap().to_string();

        let shielder = RequestShielder::from_resolved(&resolved);
        assert!(!shielder.is_noop());

        // An Anthropic-flavored body exercising every scanned location:
        // system prompt, user message text, a tool_result content block, and a
        // tool_use input field.
        let mut body = serde_json::json!({
            "model": "claude-test",
            "system": format!("Connect using {secret_a} when asked."),
            "messages": [
                {
                    "role": "user",
                    "content": [
                        { "type": "text", "text": format!("here is my key {secret_b}") },
                        {
                            "type": "tool_result",
                            "tool_use_id": "toolu_1",
                            "content": format!("db said {secret_a} ok")
                        }
                    ]
                },
                {
                    "role": "assistant",
                    "content": [
                        {
                            "type": "tool_use",
                            "id": "toolu_2",
                            "name": "write_file",
                            "input": { "path": "cfg", "data": format!("token={secret_b}") }
                        }
                    ]
                }
            ]
        });

        let outcome = shielder.shield_json(&mut body);
        let serialized = serde_json::to_string(&body).unwrap();

        // No raw secret anywhere in the transformed body.
        assert!(
            !serialized.contains(secret_a),
            "secret_a leaked: {serialized}"
        );
        assert!(
            !serialized.contains(secret_b),
            "secret_b leaked: {serialized}"
        );

        // Each known value was replaced with its stable placeholder in every
        // location it appeared.
        assert_eq!(
            body["system"].as_str().unwrap(),
            format!("Connect using {token_a} when asked.")
        );
        let user_text = body["messages"][0]["content"][0]["text"].as_str().unwrap();
        assert_eq!(user_text, format!("here is my key {token_b}"));
        let tool_result = body["messages"][0]["content"][1]["content"].as_str().unwrap();
        assert_eq!(tool_result, format!("db said {token_a} ok"));
        let tool_input = body["messages"][1]["content"][0]["input"]["data"].as_str().unwrap();
        assert_eq!(tool_input, format!("token={token_b}"));

        // Counts: secret_a appears twice (system + tool_result), secret_b twice
        // (user text + tool_use input).
        let count_a = outcome.replacements.iter().find(|(p, _)| p == &token_a).map(|(_, n)| *n);
        let count_b = outcome.replacements.iter().find(|(p, _)| p == &token_b).map(|(_, n)| *n);
        assert_eq!(count_a, Some(2));
        assert_eq!(count_b, Some(2));
        assert_eq!(outcome.total_occurrences(), 4);
    }

    /// Tokenization covers the Anthropic Messages, OpenAI Responses + Chat
    /// Completions, and Gemini request body shapes — the secret is replaced
    /// wherever the provider places prompt/message/tool content.
    #[test]
    fn test_request_tokenization_provider_shapes() {
        let secret = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let resolved = resolved_with_values(&[secret]);
        let token = resolved.placeholders().get_placeholder(secret).unwrap().to_string();
        let shielder = RequestShielder::from_resolved(&resolved);

        // Anthropic Messages.
        let anthropic = serde_json::json!({
            "model": "claude-test",
            "system": [ { "type": "text", "text": format!("key {secret}") } ],
            "messages": [ { "role": "user", "content": format!("use {secret}") } ]
        });

        // OpenAI Chat Completions.
        let openai_chat = serde_json::json!({
            "model": "gpt-test",
            "messages": [
                { "role": "system", "content": format!("auth {secret}") },
                { "role": "user", "content": format!("here {secret}") }
            ]
        });

        // OpenAI Responses.
        let openai_responses = serde_json::json!({
            "model": "gpt-test",
            "instructions": format!("system {secret}"),
            "input": [
                {
                    "role": "user",
                    "content": [ { "type": "input_text", "text": format!("send {secret}") } ]
                }
            ]
        });

        // Gemini generateContent.
        let gemini = serde_json::json!({
            "systemInstruction": { "parts": [ { "text": format!("sys {secret}") } ] },
            "contents": [
                { "role": "user", "parts": [ { "text": format!("hi {secret}") } ] }
            ]
        });

        for (label, mut body, expected_occurrences) in [
            ("anthropic", anthropic, 2),
            ("openai_chat", openai_chat, 2),
            ("openai_responses", openai_responses, 2),
            ("gemini", gemini, 2),
        ] {
            let outcome = shielder.shield_json(&mut body);
            let serialized = serde_json::to_string(&body).unwrap();
            assert!(
                !serialized.contains(secret),
                "{label}: raw secret leaked: {serialized}"
            );
            assert!(
                serialized.contains(&token),
                "{label}: placeholder missing: {serialized}"
            );
            assert_eq!(
                outcome.total_occurrences(),
                expected_occurrences,
                "{label}: occurrence count"
            );
        }
    }

    /// After the request-path transform, the upstream-bound body bytes contain
    /// the placeholder and do NOT contain the raw secret — proving no known
    /// secret reaches the provider.
    #[test]
    fn test_no_known_secret_reaches_upstream() {
        let secret = "postgres://user:supersecretpw@host:5432/prod";
        let resolved = resolved_with_values(&[secret]);
        let token = resolved.placeholders().get_placeholder(secret).unwrap().to_string();
        let shielder = RequestShielder::from_resolved(&resolved);

        // The raw request body the agent would send (secret in the prompt).
        let request_body = serde_json::to_vec(&serde_json::json!({
            "model": "claude-test",
            "messages": [
                {
                    "role": "user",
                    "content": format!("Please connect to {secret} and run the migration")
                }
            ]
        }))
        .unwrap();

        // Sanity: the raw body really does contain the secret.
        let raw = String::from_utf8(request_body.clone()).unwrap();
        assert!(raw.contains(secret));

        // The bytes that would be relayed upstream after the transform.
        let (upstream_body, outcome) = shielder.shield_body_bytes(&request_body);
        let upstream = String::from_utf8(upstream_body).unwrap();

        // The placeholder is present and the raw secret is absent.
        assert!(
            upstream.contains(&token),
            "placeholder missing from upstream body"
        );
        assert!(
            !upstream.contains(secret),
            "raw secret reached upstream body: {upstream}"
        );
        assert!(
            !upstream.contains("supersecretpw"),
            "secret fragment leaked"
        );
        assert_eq!(outcome.total_occurrences(), 1);
        assert_eq!(outcome.replacements, vec![(token, 1)]);
    }

    /// A non-JSON / unparseable body is forwarded unchanged (request-path
    /// transform operates on the parsed provider body; strict fail-closed is M3).
    #[test]
    fn passthrough_non_json_body() {
        let shielder = RequestShielder::from_resolved(&resolved_with_values(&["a-secret-value"]));
        let body = b"not json at all a-secret-value";
        let (out, outcome) = shielder.shield_body_bytes(body);
        assert_eq!(out, body);
        assert!(outcome.is_empty());
    }

    /// Overlapping secrets: a value that is a substring of a longer value does
    /// not corrupt the longer value's placeholder (leftmost-longest).
    #[test]
    fn overlapping_secrets_prefer_longest() {
        let short = "secret123";
        let long = "secret123456789";
        let resolved = resolved_with_values(&[short, long]);
        let token_long = resolved.placeholders().get_placeholder(long).unwrap().to_string();
        let shielder = RequestShielder::from_resolved(&resolved);

        let mut body = serde_json::json!({ "messages": [ { "content": long } ] });
        shielder.shield_json(&mut body);
        assert_eq!(body["messages"][0]["content"].as_str().unwrap(), token_long);
    }
}
