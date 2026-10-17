// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Outbound Secret Shielding — response-path rehydration (milestones M2 + M5).
//!
//! This module implements the **response path** of the tokenization engine
//! described in `specs/Outbound-Secret-Shielding.md`
//! ("Tokenization engine → Response path"): placeholders the provider echoes
//! back (e.g. in a tool call the model emits, "write `[AH_TKN_…]` to
//! `config.yaml`") are replaced with the **real** secret value *before* the
//! bytes reach the agent, so the agent acts on the real value while the provider
//! only ever saw the placeholder.
//!
//! Two surfaces are supported:
//!
//! - [`ResponseRehydrator::rehydrate_bytes`] for **non-streaming** response
//!   bodies: a single pass restores every placeholder occurrence.
//! - [`StreamingRehydrator`] for **streaming SSE** responses: it rehydrates
//!   across chunk boundaries by retaining a fixed-length tail buffer, so a
//!   placeholder split across two SSE frames is still restored. The tail is
//!   flushed at stream end.
//!
//! ## Map-driven matching (M5)
//!
//! Matching is **generic token-pattern + live-map reverse-lookup**, not a static
//! automaton over known values. The rehydrator scans for the fixed placeholder
//! shape `[AH_TKN_<hex>]` and, for each match, reverse-looks-up the SHARED live
//! [`crate::secret_shielding::PlaceholderMap`] (via [`PlaceholderMap::value_for`])
//! to obtain the real value. Because the request-path
//! [`crate::request_shield::RequestShieldRuntime`] mints into the SAME shared map
//! — including placeholders the M3 pattern backstop mints for *undeclared*
//! secrets — ANY minted placeholder (known OR backstop) is rehydrated when the
//! model echoes it, with no rebuild. A matched token whose value is not in the
//! map (e.g. a model-fabricated lookalike) is left verbatim and counted as an
//! *unrestored fragment* for the observability metric.
//!
//! The token shape is fixed-length, which simplifies the streaming tail buffer:
//! the carry tail is exactly `TOKEN_LEN - 1` bytes.
//!
//! ## Trust class (TPWI M16 deliverable 2)
//!
//! This module is the **reversible** half of the transform, and reversible
//! un-shielding into agent-readable state is unsafe for any session reachable by
//! a third party. Both constructors therefore take a
//! [`ah_config_types::session_trust::TrustedLocalWitness`], which a
//! `third_party_no_store` session cannot obtain — so for such a session a
//! `ResponseRehydrator` cannot be constructed and the un-shield has no code path
//! rather than a disabled one. The irreversible counterpart used at the
//! third-party relay boundary is `ah_mcp_egress::scan`.

use std::sync::{Arc, Mutex};

use regex::bytes::Regex;
use std::sync::OnceLock;

use ah_config_types::session_trust::TrustedLocalWitness;

use crate::request_shield::{ShieldDirection, ShieldOutcome};
use crate::secret_shielding::{PlaceholderMap, ResolvedSecrets};

/// Byte length of a placeholder token: `[AH_TKN_` (8) + 12 hex + `]` (1) = 21.
/// The streaming carry tail retains `TOKEN_LEN - 1` trailing bytes so a token
/// split across a chunk boundary is still matched.
const TOKEN_LEN: usize = 21;

/// The fixed generic placeholder-token pattern (`[AH_TKN_<12 hex>]`), compiled
/// once. The rehydrator matches this shape and reverse-looks-up the live map.
fn token_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\[AH_TKN_[0-9a-f]{12}\]").expect("valid placeholder token regex")
    })
}

/// A map-driven response-path rehydrator for one session.
///
/// Holds the SHARED live value↔placeholder map (the SAME [`Arc`] the request
/// runtime mints into). It matches the generic `[AH_TKN_<hex>]` token shape and
/// reverses each match through the live map, so request-minted placeholders —
/// including M3 backstop placeholders for undeclared secrets — are rehydrated on
/// the response without any static automaton rebuild.
#[derive(Debug, Clone)]
pub struct ResponseRehydrator {
    /// The shared live map. `None` for an explicit no-op rehydrator.
    map: Option<Arc<Mutex<PlaceholderMap>>>,
}

impl ResponseRehydrator {
    /// Build a rehydrator from the resolved secret set.
    ///
    /// Returns a no-op rehydrator when there are no shielded values. The map is a
    /// fresh snapshot of the resolved placeholders; prefer
    /// [`Self::for_trusted_local`] to share the *live* request-runtime map so
    /// backstop-minted placeholders are visible.
    ///
    /// # The witness (TPWI M16 deliverable 2)
    ///
    /// Requires a `&TrustedLocalWitness`. A `third_party_no_store` session holds
    /// no value of that type — see
    /// [`ah_config_types::session_trust`] — so it cannot construct a rehydrator
    /// **at all**. The reversible response-path un-shield is therefore not
    /// *refused* for a third-party session; it is unrepresentable, which is what
    /// `specs/Outbound-Secret-Shielding.md`'s "there is no code path and no
    /// config that can enable it" asks for.
    ///
    /// The reason it must be structural rather than a flag check: the agent is a
    /// **de-obfuscation oracle**. Prompt-inject it to `echo '<TOKEN>' | base64`
    /// and a rehydrator hands it the real value, which it encodes and passes to a
    /// site-writeback tool; a relay scanner looking for the plaintext finds
    /// nothing and forwards it. No boundary content-scan can recover from an
    /// un-shield that already happened.
    pub fn for_trusted_local_from_resolved(
        _trusted_local: &TrustedLocalWitness,
        resolved: &ResolvedSecrets,
    ) -> Self {
        if resolved.placeholders().is_empty() {
            return Self { map: None };
        }
        Self {
            map: Some(Arc::new(Mutex::new(resolved.placeholders().clone()))),
        }
    }

    /// Build a rehydrator over the SHARED live value↔placeholder map (M5).
    ///
    /// This is the production constructor: pass the [`Arc`] returned by
    /// [`crate::request_shield::RequestShieldRuntime::shared_map`] so a
    /// placeholder minted at request time — known OR pattern-backstop — reverses
    /// on the response path the instant the model echoes it back.
    ///
    /// Requires a `&TrustedLocalWitness`; see
    /// [`Self::for_trusted_local_from_resolved`] for why.
    pub fn for_trusted_local(
        _trusted_local: &TrustedLocalWitness,
        map: Arc<Mutex<PlaceholderMap>>,
    ) -> Self {
        Self { map: Some(map) }
    }

    /// True when this rehydrator would never replace anything.
    ///
    /// A map-backed rehydrator is never structurally a no-op: even an empty
    /// shared map may gain placeholders at request time (backstop), so we keep it
    /// active. Only the explicit `None`-map form is a no-op.
    pub fn is_noop(&self) -> bool {
        self.map.is_none()
    }

    /// The fixed placeholder-token length in bytes (0 for a no-op rehydrator).
    /// The streaming tail buffer is sized from this.
    pub fn max_placeholder_len(&self) -> usize {
        if self.is_noop() { 0 } else { TOKEN_LEN }
    }

    /// Replace every placeholder occurrence in `data` with its real secret
    /// value, accumulating per-placeholder restored counts into `counts` and the
    /// count of token-shaped fragments that could NOT be restored (no live-map
    /// entry) into `unrestored`.
    ///
    /// Returns `Some(replaced)` when at least one placeholder was restored,
    /// `None` when the input is unchanged.
    fn rehydrate_into(
        &self,
        data: &[u8],
        counts: &mut std::collections::HashMap<String, usize>,
        unrestored: &mut usize,
    ) -> Option<Vec<u8>> {
        let map = self.map.as_ref()?;
        let guard = map.lock().unwrap();
        let mut result: Option<Vec<u8>> = None;
        let mut last_end = 0usize;
        for m in token_regex().find_iter(data) {
            // SAFETY: the regex matches only ASCII `[AH_TKN_<hex>]`, so the match
            // is valid UTF-8.
            let token = std::str::from_utf8(&data[m.start()..m.end()]).unwrap();
            match guard.value_for(token) {
                Some(value) => {
                    let out = result.get_or_insert_with(Vec::new);
                    out.extend_from_slice(&data[last_end..m.start()]);
                    out.extend_from_slice(value.as_bytes());
                    last_end = m.end();
                    *counts.entry(token.to_string()).or_insert(0) += 1;
                }
                None => {
                    // A token-shaped fragment we did not mint (model-fabricated or
                    // from another session): leave it verbatim, count it for the
                    // unrestored-fragment metric.
                    *unrestored += 1;
                }
            }
        }
        if let Some(out) = result.as_mut() {
            out.extend_from_slice(&data[last_end..]);
        }
        result
    }

    /// Rehydrate a complete (non-streaming) response body: replace every
    /// placeholder with its real value and return the restored bytes plus the
    /// per-secret occurrence counts (neutral placeholder + count, never the
    /// value).
    pub fn rehydrate_bytes(&self, data: &[u8]) -> (Vec<u8>, ShieldOutcome) {
        if self.is_noop() || data.is_empty() {
            return (data.to_vec(), ShieldOutcome::default());
        }
        let mut counts = std::collections::HashMap::new();
        let mut unrestored = 0usize;
        match self.rehydrate_into(data, &mut counts, &mut unrestored) {
            Some(replaced) => (replaced, Self::outcome(counts, unrestored)),
            None => (data.to_vec(), Self::outcome(counts, unrestored)),
        }
    }

    /// Build a [`ShieldOutcome`] (response direction) from per-token counts and
    /// the unrestored-fragment tally.
    fn outcome(
        counts: std::collections::HashMap<String, usize>,
        unrestored: usize,
    ) -> ShieldOutcome {
        let mut replacements: Vec<(String, usize)> = counts.into_iter().collect();
        // Deterministic ordering for stable events/tests.
        replacements.sort();
        ShieldOutcome {
            replacements,
            unrestored_fragments: unrestored,
        }
    }

    /// Direction tag for events emitted by this rehydrator.
    pub fn direction() -> ShieldDirection {
        ShieldDirection::Response
    }

    /// Start a streaming rehydration session for an SSE / chunked response.
    pub fn stream(&self) -> StreamingRehydrator<'_> {
        StreamingRehydrator {
            rehydrator: self,
            pending: Vec::new(),
            counts: std::collections::HashMap::new(),
            unrestored: 0,
        }
    }
}

/// Stateful rehydrator for a streaming (SSE / chunked) response.
///
/// Feed each upstream chunk to [`Self::push`]; it returns the bytes that are now
/// safe to forward to the agent, holding back a trailing tail short enough that
/// it could still be the prefix of a placeholder split across the next chunk.
/// Call [`Self::finish`] at stream end to flush that tail (rehydrating any
/// placeholder that completed exactly at the boundary, and emitting any partial
/// trailing bytes verbatim).
pub struct StreamingRehydrator<'a> {
    rehydrator: &'a ResponseRehydrator,
    /// Bytes carried over from previous chunks that have not yet been flushed
    /// because they could be the start of a placeholder.
    pending: Vec<u8>,
    /// Per-token restored counts (neutral placeholder → occurrences).
    counts: std::collections::HashMap<String, usize>,
    /// Count of token-shaped fragments seen but not restorable from the map.
    unrestored: usize,
}

impl<'a> StreamingRehydrator<'a> {
    /// Feed the next chunk; returns the bytes safe to forward downstream now.
    ///
    /// Invariant: the returned bytes plus all future returns plus the final
    /// [`Self::finish`] output equal `rehydrate_bytes(concat(all chunks))`, so a
    /// placeholder split across any number of chunk boundaries is restored
    /// exactly once and non-placeholder bytes are never corrupted.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let Some(map) = self.rehydrator.map.as_ref() else {
            return chunk.to_vec();
        };
        self.pending.extend_from_slice(chunk);

        // Process every *complete* placeholder match in the buffer. A fully
        // matched fixed-length token will never grow, and the live map is stable
        // for the duration of a response stream (all request-minted placeholders
        // already exist), so a complete token is final NOW: it is either restored
        // from the map or it is an unmintable (model-fabricated/mangled) fragment
        // that can never become restorable later. We therefore handle each
        // complete token immediately — emit the restored value or the verbatim
        // fragment, count it exactly once, and advance past it — so it is never
        // re-scanned. Only a trailing *partial* prefix (the last `TOKEN_LEN - 1`
        // bytes after the last complete token) is carried back, because that
        // alone could be the start of a placeholder that completes next chunk.
        let guard = map.lock().unwrap();
        let mut out: Vec<u8> = Vec::new();
        let mut cursor = 0usize;
        for m in token_regex().find_iter(&self.pending) {
            out.extend_from_slice(&self.pending[cursor..m.start()]);
            let token = std::str::from_utf8(&self.pending[m.start()..m.end()]).unwrap();
            match guard.value_for(token) {
                Some(value) => {
                    out.extend_from_slice(value.as_bytes());
                    *self.counts.entry(token.to_string()).or_insert(0) += 1;
                }
                None => {
                    // Unmintable token-shaped fragment: forward verbatim and count
                    // once for the unrestored-fragment metric.
                    out.extend_from_slice(&self.pending[m.start()..m.end()]);
                    self.unrestored += 1;
                }
            }
            cursor = m.end();
        }
        drop(guard);
        // Carry back only a trailing partial-token prefix from the bytes after the
        // last complete token; emit everything before it.
        let keep = TOKEN_LEN.saturating_sub(1);
        let rest_len = self.pending.len() - cursor;
        let emit_extra = rest_len.saturating_sub(keep);
        out.extend_from_slice(&self.pending[cursor..cursor + emit_extra]);
        cursor += emit_extra;
        self.pending.drain(..cursor);
        out
    }

    /// Flush the carried tail at stream end: rehydrate any placeholder that
    /// completed exactly at the end of the stream and emit the remaining bytes.
    pub fn finish(mut self) -> (Vec<u8>, ShieldOutcome) {
        let rehydrated = self.flush_at_boundary();
        let outcome = ResponseRehydrator::outcome(self.counts, self.unrestored);
        (rehydrated, outcome)
    }

    /// Flush the carried tail at a point the caller knows no placeholder
    /// spans, and keep streaming. The Active Proxy note (Agent Notification
    /// Channel M5) is written at a structured-item boundary of the response —
    /// between SSE events, or at the end of a JSON string or array — where a
    /// placeholder can neither continue nor complete, so emitting the tail
    /// there is exactly what the stream would have emitted, and the note's
    /// bytes can follow without being mistaken for the rest of a placeholder.
    pub fn flush_at_boundary(&mut self) -> Vec<u8> {
        let pending = std::mem::take(&mut self.pending);
        if self.rehydrator.is_noop() || pending.is_empty() {
            return pending;
        }
        self.rehydrator
            .rehydrate_into(&pending, &mut self.counts, &mut self.unrestored)
            .unwrap_or(pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::secret_shielding::{
        SecretShieldMode, SecretShieldingConfig, SecretSource,
    };

    /// A trusted-local session's class, for the fixtures below.
    ///
    /// Goes through the real decision function
    /// ([`ah_config_types::session_trust::SessionTrustClass::for_session`]) rather
    /// than fabricating a witness: a `#[cfg(test)]` back door that minted one
    /// would be an escape hatch around the control the witness exists to be.
    fn trusted_local_class() -> ah_config_types::session_trust::SessionTrustClass {
        ah_config_types::session_trust::SessionTrustClass::for_session(
            ah_config_types::session_trust::ThirdPartyGrantPresence::Absent,
        )
    }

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

    /// Placeholders in a complete (non-streaming) response body are restored to
    /// their real values before reaching the agent.
    #[test]
    fn test_response_rehydration_non_streaming() {
        let secret_a = "supersecret-db-password-1234";
        let secret_b = "sk-live-AAAA1111BBBB2222CCCC";
        let resolved = resolved_with_values(&[secret_a, secret_b]);
        let token_a = resolved.placeholders().get_placeholder(secret_a).unwrap().to_string();
        let token_b = resolved.placeholders().get_placeholder(secret_b).unwrap().to_string();

        let rehydrator = ResponseRehydrator::for_trusted_local_from_resolved(
            trusted_local_class().trusted_local().expect("trusted-local"),
            &resolved,
        );
        assert!(!rehydrator.is_noop());

        // A model response (e.g. a tool call) that echoes both placeholders.
        let body = format!(
            "{{\"tool\":\"write_file\",\"path\":\"cfg\",\"data\":\"db={token_a}\\nkey={token_b}\\nalso {token_a}\"}}"
        );
        let (out, outcome) = rehydrator.rehydrate_bytes(body.as_bytes());
        let restored = String::from_utf8(out).unwrap();

        // Real values are present; no placeholder survives.
        assert!(
            restored.contains(secret_a),
            "secret_a not restored: {restored}"
        );
        assert!(
            restored.contains(secret_b),
            "secret_b not restored: {restored}"
        );
        assert!(
            !restored.contains(&token_a),
            "token_a leaked to agent: {restored}"
        );
        assert!(
            !restored.contains(&token_b),
            "token_b leaked to agent: {restored}"
        );

        // Occurrence counts: token_a twice, token_b once.
        let count_a = outcome.replacements.iter().find(|(p, _)| p == &token_a).map(|(_, n)| *n);
        let count_b = outcome.replacements.iter().find(|(p, _)| p == &token_b).map(|(_, n)| *n);
        assert_eq!(count_a, Some(2));
        assert_eq!(count_b, Some(1));
        assert_eq!(outcome.total_occurrences(), 3);

        // A body with no placeholder is returned unchanged.
        let (plain, plain_outcome) = rehydrator.rehydrate_bytes(b"nothing to see here");
        assert_eq!(plain, b"nothing to see here");
        assert!(plain_outcome.is_empty());
    }

    /// A placeholder split across two SSE chunk boundaries is correctly restored
    /// by the streaming rehydrator's tail buffer.
    #[test]
    fn test_response_rehydration_streaming_split_token() {
        let secret = "postgres://user:supersecretpw@host:5432/prod";
        let resolved = resolved_with_values(&[secret]);
        let token = resolved.placeholders().get_placeholder(secret).unwrap().to_string();
        let rehydrator = ResponseRehydrator::for_trusted_local_from_resolved(
            trusted_local_class().trusted_local().expect("trusted-local"),
            &resolved,
        );

        // Build an SSE-shaped response that contains the placeholder, then split
        // it at a byte offset that falls in the MIDDLE of the placeholder token,
        // so the token straddles the chunk boundary.
        let full = format!("data: {{\"text\":\"value is {token} end\"}}\n\n");
        let split_at = full.find(&token).unwrap() + token.len() / 2;
        // Sanity: the split really bisects the placeholder (neither half is the
        // whole token).
        let (chunk1, chunk2) = full.split_at(split_at);
        assert!(
            !chunk1.contains(&token),
            "chunk1 unexpectedly holds the whole token"
        );
        assert!(
            !chunk2.contains(&token),
            "chunk2 unexpectedly holds the whole token"
        );
        assert!(chunk1.ends_with(&token[..token.len() / 2]));

        let mut stream = rehydrator.stream();
        let mut emitted = Vec::new();
        emitted.extend_from_slice(&stream.push(chunk1.as_bytes()));
        emitted.extend_from_slice(&stream.push(chunk2.as_bytes()));
        let (tail, outcome) = stream.finish();
        emitted.extend_from_slice(&tail);

        let restored = String::from_utf8(emitted).unwrap();
        // The split placeholder was restored to the real secret exactly once,
        // and no placeholder fragment survives in the agent-facing bytes.
        assert!(
            restored.contains(secret),
            "split placeholder not restored: {restored}"
        );
        assert!(!restored.contains(&token), "token survived: {restored}");
        assert!(
            !restored.contains("[AH_TKN_"),
            "placeholder fragment leaked: {restored}"
        );
        // The surrounding SSE framing is preserved byte-for-byte.
        assert_eq!(restored, full.replace(&token, secret));
        assert_eq!(outcome.total_occurrences(), 1);
    }

    /// A placeholder split across many tiny single-byte chunks is still restored
    /// exactly once (stresses the carry-tail invariant).
    #[test]
    fn streaming_byte_by_byte_restores_once() {
        let secret = "a-very-secret-connection-string";
        let resolved = resolved_with_values(&[secret]);
        let token = resolved.placeholders().get_placeholder(secret).unwrap().to_string();
        let rehydrator = ResponseRehydrator::for_trusted_local_from_resolved(
            trusted_local_class().trusted_local().expect("trusted-local"),
            &resolved,
        );

        let full = format!("prefix {token} suffix {token}!");
        let mut stream = rehydrator.stream();
        let mut emitted = Vec::new();
        for b in full.as_bytes() {
            emitted.extend_from_slice(&stream.push(&[*b]));
        }
        let (tail, outcome) = stream.finish();
        emitted.extend_from_slice(&tail);

        let restored = String::from_utf8(emitted).unwrap();
        assert_eq!(restored, full.replace(&token, secret));
        assert_eq!(outcome.total_occurrences(), 2);
    }

    /// A no-op rehydrator (no shielded values) forwards bytes untouched.
    #[test]
    fn noop_rehydrator_passthrough() {
        let resolved = resolved_with_values(&[]);
        let rehydrator = ResponseRehydrator::for_trusted_local_from_resolved(
            trusted_local_class().trusted_local().expect("trusted-local"),
            &resolved,
        );
        assert!(rehydrator.is_noop());
        let (out, outcome) = rehydrator.rehydrate_bytes(b"[AH_TKN_deadbeef0000] passthrough");
        assert_eq!(out, b"[AH_TKN_deadbeef0000] passthrough");
        assert!(outcome.is_empty());

        let mut stream = rehydrator.stream();
        let mut emitted = stream.push(b"hello ");
        emitted.extend_from_slice(&stream.push(b"world"));
        let (tail, _) = stream.finish();
        emitted.extend_from_slice(&tail);
        assert_eq!(emitted, b"hello world");
    }

    /// M5 (deliverable 1 — closes the M3/M4 deferred gap): a secret that is
    /// detected ONLY by the M3 pattern backstop (an *undeclared* secret, never in
    /// the known-value manifest) is tokenized on the request; when the model
    /// echoes that placeholder back in the response, the SHARED-map rehydrator
    /// restores it to the REAL value. The static known-value automaton of M2/M3
    /// could not do this; the map-driven rehydrator can because it reverse-looks-up
    /// the SAME live map the backstop minted into.
    #[test]
    fn test_backstop_placeholder_rehydrated_on_response() {
        use crate::request_shield::{RequestShieldRuntime, ShieldDecision};

        // A runtime with the pattern backstop ON and NO declared known values, so
        // the placeholder can only come from the backstop path.
        let config = SecretShieldingConfig {
            mode: Some(SecretShieldMode::On),
            patterns: Some(true),
            secrets: vec![SecretSource {
                values: vec![],
                min_length: Some(4),
                ..Default::default()
            }],
        };
        let resolved = ResolvedSecrets::resolve(&config);
        let runtime = RequestShieldRuntime::from_resolved(&resolved);
        // The rehydrator references the SAME live map the runtime mints into.
        let rehydrator = ResponseRehydrator::for_trusted_local(
            trusted_local_class().trusted_local().expect("trusted-local"),
            runtime.shared_map(),
        );

        // An undeclared GitHub token in the outbound request.
        let undeclared = "ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8";
        let body = serde_json::to_vec(&serde_json::json!({
            "messages": [ { "role": "user", "content": format!("auth with {undeclared}") } ]
        }))
        .unwrap();

        let placeholder = match runtime.shield_outbound(&body) {
            ShieldDecision::Forward { backstop, .. } => {
                assert_eq!(backstop.hits.len(), 1, "backstop should fire once");
                backstop.hits[0].placeholder.clone()
            }
            ShieldDecision::Blocked { reason } => panic!("unexpected block: {reason}"),
        };

        // Sanity: before the request minted it, the placeholder is a real token.
        assert!(placeholder.starts_with("[AH_TKN_"));

        // The model echoes the backstop-minted placeholder back in a tool call.
        let response = format!("{{\"tool\":\"write\",\"data\":\"token={placeholder}\"}}");
        let (restored, outcome) = rehydrator.rehydrate_bytes(response.as_bytes());
        let restored = String::from_utf8(restored).unwrap();

        // The REAL undeclared secret is delivered to the agent, no placeholder
        // survives, and the backstop value round-trips end-to-end.
        assert!(
            restored.contains(undeclared),
            "backstop secret not rehydrated: {restored}"
        );
        assert!(
            !restored.contains(&placeholder),
            "placeholder survived: {restored}"
        );
        assert_eq!(outcome.total_occurrences(), 1);
        assert_eq!(outcome.unrestored_fragments(), 0);
    }

    /// M5 mangling metric: a placeholder-shaped fragment that was never minted
    /// (e.g. fabricated by the model, or from a different session) is left
    /// verbatim and counted as an unrestored fragment, while a legitimately
    /// minted placeholder in the same body is restored.
    #[test]
    fn unrestored_placeholder_fragment_is_counted() {
        let secret = "supersecret-db-password-1234";
        let resolved = resolved_with_values(&[secret]);
        let token = resolved.placeholders().get_placeholder(secret).unwrap().to_string();
        let rehydrator = ResponseRehydrator::for_trusted_local_from_resolved(
            trusted_local_class().trusted_local().expect("trusted-local"),
            &resolved,
        );

        // One real token + one token-shaped fragment we never minted.
        let fabricated = "[AH_TKN_ffffffffffff]";
        assert_ne!(&token, fabricated);
        let body = format!("real={token} fake={fabricated}");
        let (out, outcome) = rehydrator.rehydrate_bytes(body.as_bytes());
        let restored = String::from_utf8(out).unwrap();

        assert!(
            restored.contains(secret),
            "real token not restored: {restored}"
        );
        // The fabricated token is left verbatim (we cannot invent a value).
        assert!(
            restored.contains(fabricated),
            "fabricated token mangled: {restored}"
        );
        assert_eq!(outcome.total_occurrences(), 1, "one real restoration");
        assert_eq!(
            outcome.unrestored_fragments(),
            1,
            "the fabricated token must be counted as unrestored"
        );
    }

    /// M5 streaming metric regression: an unmintable token-shaped fragment that
    /// arrives split across SSE chunk boundaries (so part of it lands in the
    /// streaming rehydrator's retained carry tail and is re-scanned on the next
    /// `push`) must be counted EXACTLY ONCE across the whole stream — not once per
    /// `push` that re-scans the retained tail. Restoration correctness is
    /// unchanged: the fragment is still forwarded verbatim.
    #[test]
    fn streaming_unrestored_fragment_counted_once_across_chunks() {
        let secret = "supersecret-db-password-1234";
        let resolved = resolved_with_values(&[secret]);
        let token = resolved.placeholders().get_placeholder(secret).unwrap().to_string();
        let rehydrator = ResponseRehydrator::for_trusted_local_from_resolved(
            trusted_local_class().trusted_local().expect("trusted-local"),
            &resolved,
        );

        // A token-shaped fragment we never minted (no live-map entry), placed at
        // the END of the stream so it spends multiple `push` calls sitting in the
        // carry tail before `finish` drains it. A naive scanner that re-counted the
        // retained tail on every `push` would report this fragment 2+ times.
        let fabricated = "[AH_TKN_ffffffffffff]";
        assert_ne!(&token, fabricated);
        // Real token first (restored early), then a long run of prose, then the
        // fabricated fragment last so its bytes linger in the tail.
        let full = format!("start {token} middle.......................... end {fabricated}");

        // Feed the stream one byte at a time: the worst case for re-scanning the
        // retained tail, since the fabricated token sits fully matched in the tail
        // for many consecutive `push` calls (each adding one byte) before EOF.
        let mut stream = rehydrator.stream();
        let mut emitted = Vec::new();
        for b in full.as_bytes() {
            emitted.extend_from_slice(&stream.push(&[*b]));
        }
        let (tail, outcome) = stream.finish();
        emitted.extend_from_slice(&tail);

        let restored = String::from_utf8(emitted).unwrap();
        // Correctness: the real token restored, the fabricated one forwarded
        // verbatim, framing intact.
        assert_eq!(restored, full.replace(&token, secret));
        assert!(
            restored.contains(fabricated),
            "fabricated fragment must survive verbatim: {restored}"
        );
        assert_eq!(outcome.total_occurrences(), 1, "one real restoration");
        // The metric: counted exactly once, NOT once per re-scan of the tail.
        assert_eq!(
            outcome.unrestored_fragments(),
            1,
            "unmintable fragment in the carry tail must be counted exactly once"
        );
    }
}
