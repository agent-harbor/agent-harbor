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

use std::sync::Mutex;

use ah_config_types::secret_shielding::SecretShieldMode;
use aho_corasick::{AhoCorasick, MatchKind};

use crate::pattern_backstop::{BackstopOutcome, PatternBackstop, PatternHit};
use crate::secret_shielding::{PlaceholderMap, ResolvedSecrets};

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

impl SecretShieldedEvent {
    /// Convert into the SSZ wire form carried over the notification socket to
    /// the recorder. Only the neutral placeholder name, occurrence count, and
    /// direction are carried — never the real secret value.
    pub fn to_notification(&self) -> crate::notification_socket::ShieldingEventData {
        use crate::notification_socket::{shielding_directions, shielding_event_kinds};
        let direction = match self.direction {
            ShieldDirection::Request => shielding_directions::REQUEST,
            ShieldDirection::Response => shielding_directions::RESPONSE,
        };
        crate::notification_socket::ShieldingEventData {
            session_id: self.session_id.clone().into_bytes(),
            kind: shielding_event_kinds::SHIELDED,
            secret_name: self.secret_name.clone().into_bytes(),
            occurrences: self.occurrences as u32,
            direction,
            reason: Vec::new(),
            received_at_ns: now_ns(),
        }
    }
}

/// Build a `SecretLeakBlocked` notification (strict-mode block). Carries the
/// non-sensitive `reason` only — never the secret value.
pub fn secret_leak_blocked_notification(
    session_id: &str,
    reason: &str,
) -> crate::notification_socket::ShieldingEventData {
    use crate::notification_socket::{shielding_directions, shielding_event_kinds};
    crate::notification_socket::ShieldingEventData {
        session_id: session_id.as_bytes().to_vec(),
        kind: shielding_event_kinds::LEAK_BLOCKED,
        secret_name: Vec::new(),
        occurrences: 0,
        direction: shielding_directions::NONE,
        reason: reason.as_bytes().to_vec(),
        received_at_ns: now_ns(),
    }
}

/// Build a `SecretShieldDegraded` notification (on-mode unscannable forward).
/// Carries the non-sensitive `reason` only — never the secret value.
pub fn secret_shield_degraded_notification(
    session_id: &str,
    reason: &str,
) -> crate::notification_socket::ShieldingEventData {
    use crate::notification_socket::{shielding_directions, shielding_event_kinds};
    crate::notification_socket::ShieldingEventData {
        session_id: session_id.as_bytes().to_vec(),
        kind: shielding_event_kinds::DEGRADED,
        secret_name: Vec::new(),
        occurrences: 0,
        direction: shielding_directions::NONE,
        reason: reason.as_bytes().to_vec(),
        received_at_ns: now_ns(),
    }
}

/// Monotonic-ish wall-clock timestamp in nanoseconds since the Unix epoch.
fn now_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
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

/// The decision the request-path shielding stage reaches for one outbound
/// inference body, combining the M1 known-value transform, the M3
/// pattern/entropy backstop, and the strict-mode fail-closed gate.
#[derive(Debug)]
pub enum ShieldDecision {
    /// Forward the (possibly rewritten) body upstream. `bytes` are the shielded
    /// bytes; `known` carries the M1 known-value replacements and `backstop`
    /// carries the M3 pattern hits (both for observability — never raw values).
    Forward {
        /// Shielded body bytes to relay upstream and record downstream.
        bytes: Vec<u8>,
        /// M1 known-value replacements (placeholder + occurrence count).
        known: ShieldOutcome,
        /// M3 pattern-backstop detections (placeholder + detector + count).
        backstop: BackstopOutcome,
        /// True when `on` mode forwarded a body it could not fully scan
        /// (unparseable / non-JSON). The caller records a degraded signal.
        degraded: bool,
    },
    /// `strict` mode: the body could not be fully scanned, so it is **blocked**
    /// rather than relayed unshielded. `reason` is a non-sensitive description.
    Blocked {
        /// Why the request was blocked (no secret material).
        reason: String,
    },
}

/// The full request-path shielding runtime for one session: the M1 known-value
/// tokenizer, the optional M3 pattern/entropy backstop, the shared session
/// value↔placeholder map, and the shielding mode that drives strict fail-closed.
///
/// This bundles the per-session mutable state (the [`PlaceholderMap`], which the
/// backstop appends pattern-detected values to) so the MITM can run the complete
/// outbound-scan decision in one call.
pub struct RequestShieldRuntime {
    shielder: RequestShielder,
    backstop: Option<PatternBackstop>,
    mode: SecretShieldMode,
    /// Declared known values, so the backstop can skip anything the M1 path owns.
    known_values: Vec<String>,
    /// The shared session map. The M1 placeholders were pre-assigned here at
    /// session start; the M3 backstop mints additional placeholders into it so a
    /// pattern-detected value round-trips through the same map.
    map: Mutex<PlaceholderMap>,
}

impl RequestShieldRuntime {
    /// Build the request-path runtime from the resolved secret set. The backstop
    /// is constructed only when the `patterns` flag is enabled in the config.
    pub fn from_resolved(resolved: &ResolvedSecrets) -> Self {
        let shielder = RequestShielder::from_resolved(resolved);
        let backstop = if resolved.patterns_enabled() {
            Some(PatternBackstop::new())
        } else {
            None
        };
        let known_values = resolved
            .known_values()
            .iter()
            .map(|kv| kv.value.clone())
            .filter(|v| !v.is_empty())
            .collect();
        Self {
            shielder,
            backstop,
            mode: resolved.mode(),
            known_values,
            map: Mutex::new(resolved.placeholders().clone()),
        }
    }

    /// The shielding mode for this session.
    pub fn mode(&self) -> SecretShieldMode {
        self.mode
    }

    /// Reverse a placeholder back to its real value, consulting the live shared
    /// map (so pattern-minted placeholders, not just the M1 pre-assigned ones,
    /// round-trip). Used by the response path to rehydrate backstop detections.
    pub fn value_for(&self, placeholder: &str) -> Option<String> {
        self.map.lock().unwrap().value_for(placeholder).map(str::to_string)
    }

    /// Run the complete outbound-scan decision over a raw inference request body.
    ///
    /// 1. Parse the body as JSON. On a non-JSON / unparseable body: in `strict`
    ///    mode return [`ShieldDecision::Blocked`] (fail closed); in `on` mode
    ///    return the body unchanged, marked `degraded`.
    /// 2. Apply the M1 known-value tokenization over every string leaf.
    /// 3. When the backstop is enabled, scan for undeclared secrets, minting
    ///    placeholders in the shared map and tokenizing them in place.
    /// 4. Re-serialize and return the shielded bytes plus both outcomes.
    pub fn shield_outbound(&self, body: &[u8]) -> ShieldDecision {
        if body.is_empty() {
            return ShieldDecision::Forward {
                bytes: Vec::new(),
                known: ShieldOutcome::default(),
                backstop: BackstopOutcome::default(),
                degraded: false,
            };
        }

        let mut json = match serde_json::from_slice::<serde_json::Value>(body) {
            Ok(json) => json,
            Err(_) => {
                // Unscannable body (not the JSON we expect to parse and walk).
                if self.mode == SecretShieldMode::Strict {
                    return ShieldDecision::Blocked {
                        reason: "outbound inference body is not parseable JSON; \
                                 blocked in strict mode to avoid leaking an unscanned secret"
                            .to_string(),
                    };
                }
                // `on` mode: best-effort — forward unchanged, flagged degraded.
                return ShieldDecision::Forward {
                    bytes: body.to_vec(),
                    known: ShieldOutcome::default(),
                    backstop: BackstopOutcome::default(),
                    degraded: true,
                };
            }
        };

        // M1: known-value tokenization.
        let known = self.shielder.shield_json(&mut json);

        // M3: pattern/entropy backstop over undeclared secrets.
        let backstop = match &self.backstop {
            Some(backstop) => {
                let mut map = self.map.lock().unwrap();
                backstop.scan_json(&mut json, &self.known_values, &mut map)
            }
            None => BackstopOutcome::default(),
        };

        if known.is_empty() && backstop.is_empty() {
            // Nothing matched; forward the original bytes to avoid a needless
            // re-serialization (and any key-ordering churn).
            return ShieldDecision::Forward {
                bytes: body.to_vec(),
                known,
                backstop,
                degraded: false,
            };
        }

        match serde_json::to_vec(&json) {
            Ok(bytes) => ShieldDecision::Forward {
                bytes,
                known,
                backstop,
                degraded: false,
            },
            Err(_) => {
                // Re-serialization of a value we just parsed should never fail.
                // Treat it as an unscannable body: block in strict, forward
                // (degraded) otherwise — never relay a half-shielded body.
                if self.mode == SecretShieldMode::Strict {
                    ShieldDecision::Blocked {
                        reason: "outbound inference body could not be re-serialized after \
                                 shielding; blocked in strict mode"
                            .to_string(),
                    }
                } else {
                    ShieldDecision::Forward {
                        bytes: body.to_vec(),
                        known: ShieldOutcome::default(),
                        backstop: BackstopOutcome::default(),
                        degraded: true,
                    }
                }
            }
        }
    }
}

/// One promotable detection event for an undeclared secret found by the M3
/// backstop. Carries the neutral placeholder and the detector name so the user
/// can promote the value to the manifest — **never** the raw secret value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternDetectionEvent {
    /// Session identifier (origin host).
    pub session_id: String,
    /// Neutral placeholder token minted for the detected value. Safe to record.
    pub secret_name: String,
    /// Detector that fired (signature name or `high-entropy`).
    pub detector: String,
    /// Occurrences tokenized in this body.
    pub occurrences: usize,
}

impl PatternDetectionEvent {
    /// Build a promotable detection event from a backstop [`PatternHit`].
    pub fn from_hit(session_id: &str, hit: &PatternHit) -> Self {
        PatternDetectionEvent {
            session_id: session_id.to_string(),
            secret_name: hit.placeholder.clone(),
            detector: hit.detector.clone(),
            occurrences: hit.occurrences,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::secret_shielding::{SecretShieldingConfig, SecretSource};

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

    /// Build a [`RequestShieldRuntime`] with the given mode, declared known
    /// values, and pattern-backstop flag.
    fn runtime(mode: SecretShieldMode, known: &[&str], patterns: bool) -> RequestShieldRuntime {
        let config = SecretShieldingConfig {
            mode: Some(mode),
            patterns: Some(patterns),
            secrets: vec![SecretSource {
                values: known.iter().map(|v| v.to_string()).collect(),
                min_length: Some(4),
                ..Default::default()
            }],
        };
        let resolved = ResolvedSecrets::resolve(&config);
        RequestShieldRuntime::from_resolved(&resolved)
    }

    /// M3: the pattern/entropy backstop detects an undeclared secret-shaped value
    /// that is NOT in the known-value manifest, tokenizes it with a placeholder,
    /// records the value↔placeholder pair in the shared session map (so
    /// `value_for(placeholder)` returns it), and the raw secret is absent from the
    /// shielded outbound body.
    #[test]
    fn test_pattern_backstop_detects_undeclared_secret() {
        // A GitHub token (ghp_ + 36 chars) that the operator did NOT declare in
        // the manifest.
        let undeclared = "ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8";
        // The runtime has one unrelated declared known value, plus the backstop on.
        let rt = runtime(SecretShieldMode::On, &["unrelated-declared-secret"], true);

        let body = serde_json::to_vec(&serde_json::json!({
            "model": "claude-test",
            "messages": [
                { "role": "user", "content": format!("please use {undeclared} to auth") }
            ]
        }))
        .unwrap();

        let decision = rt.shield_outbound(&body);
        let (bytes, backstop) = match decision {
            ShieldDecision::Forward {
                bytes, backstop, ..
            } => (bytes, backstop),
            ShieldDecision::Blocked { reason } => panic!("unexpected block: {reason}"),
        };

        // The backstop fired exactly once for the undeclared value.
        assert_eq!(backstop.hits.len(), 1, "expected one undeclared-secret hit");
        let hit = &backstop.hits[0];
        assert_eq!(hit.detector, "github-token");
        assert_eq!(hit.occurrences, 1);

        // The placeholder round-trips through the SHARED session map: the
        // pattern-minted value reverses to the exact original secret.
        assert_eq!(rt.value_for(&hit.placeholder).as_deref(), Some(undeclared));

        // The raw undeclared secret is absent from the outbound body; the
        // neutral placeholder is present in its place.
        let outbound = String::from_utf8(bytes).unwrap();
        assert!(
            !outbound.contains(undeclared),
            "undeclared secret leaked to outbound body: {outbound}"
        );
        assert!(
            outbound.contains(&hit.placeholder),
            "placeholder missing from outbound body: {outbound}"
        );
    }

    /// M3 false-positive guard: with the backstop enabled, an ordinary
    /// natural-language body (no secret-shaped values) is forwarded unchanged and
    /// produces no detections.
    #[test]
    fn pattern_backstop_no_false_positive_on_prose() {
        let rt = runtime(SecretShieldMode::On, &[], true);
        let body = serde_json::to_vec(&serde_json::json!({
            "system": "You are a helpful assistant. Refactor the function cleanly.",
            "messages": [ { "role": "user", "content": "Please bump version 1.2.3 today." } ]
        }))
        .unwrap();
        let decision = rt.shield_outbound(&body);
        match decision {
            ShieldDecision::Forward {
                backstop,
                known,
                degraded,
                bytes,
            } => {
                assert!(backstop.is_empty(), "false positive: {backstop:?}");
                assert!(known.is_empty());
                assert!(!degraded);
                // Body forwarded byte-for-byte (no rewrite happened).
                assert_eq!(bytes, body);
            }
            ShieldDecision::Blocked { reason } => panic!("unexpected block: {reason}"),
        }
    }

    /// M3 strict mode fail-closed: an unscannable (non-JSON) outbound inference
    /// body is BLOCKED in `strict` mode (not relayed unshielded), and the SAME
    /// body is forwarded (degraded) in `on` mode — proving the mode distinction.
    #[test]
    fn test_strict_mode_fail_closed_on_unscannable_body() {
        // A body that is NOT parseable as the JSON we expect to walk. A secret
        // could be hiding in here and we cannot scan it.
        let unscannable: &[u8] = b"\x00\x01not-json-at-all binary garbage ghp_secretishlooking";

        // strict: the request is blocked rather than forwarded unshielded.
        let strict_rt = runtime(SecretShieldMode::Strict, &["a-declared-secret"], false);
        match strict_rt.shield_outbound(unscannable) {
            ShieldDecision::Blocked { reason } => {
                assert!(!reason.is_empty(), "block reason should be descriptive");
                // The fail-closed signal must never carry secret material.
                assert!(!reason.contains("ghp_secretishlooking"));
            }
            ShieldDecision::Forward { .. } => {
                panic!("strict mode must block an unscannable outbound body");
            }
        }

        // on: the SAME body is forwarded unchanged, flagged degraded.
        let on_rt = runtime(SecretShieldMode::On, &["a-declared-secret"], false);
        match on_rt.shield_outbound(unscannable) {
            ShieldDecision::Forward {
                bytes,
                degraded,
                known,
                backstop,
            } => {
                assert_eq!(bytes, unscannable, "on mode must forward the body verbatim");
                assert!(degraded, "on mode must record a degraded signal");
                assert!(known.is_empty());
                assert!(backstop.is_empty());
            }
            ShieldDecision::Blocked { reason } => {
                panic!("on mode must NOT block; got block: {reason}");
            }
        }
    }
}
