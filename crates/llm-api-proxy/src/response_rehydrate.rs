// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Outbound Secret Shielding — response-path rehydration (milestone M2).
//!
//! This module implements the **response path** of the tokenization engine
//! described in `specs/Public/Outbound-Secret-Shielding.md`
//! ("Tokenization engine → Response path"): placeholders the provider echoes
//! back (e.g. in a tool call the model emits, "write `[AH_TKN_…]` to
//! `config.yaml`") are replaced with the **real** secret value *before* the
//! bytes reach the agent, so the agent acts on the real value while the provider
//! only ever saw the placeholder.
//!
//! Two surfaces are supported:
//!
//! - [`ResponseRehydrator::rehydrate_bytes`] for **non-streaming** response
//!   bodies: a single multi-pattern pass restores every placeholder occurrence.
//! - [`StreamingRehydrator`] for **streaming SSE** responses: it rehydrates
//!   across chunk boundaries by retaining a tail buffer at least as long as the
//!   longest placeholder, so a placeholder split across two SSE frames is still
//!   restored. The tail is flushed at stream end.
//!
//! Matching is byte-exact multi-pattern via [`aho_corasick`]; the response body
//! is not assumed to be JSON (SSE frames are `data:`-prefixed JSON fragments, raw
//! text, etc.), so rehydration operates on the raw bytes and never corrupts a
//! non-placeholder span.

use aho_corasick::{AhoCorasick, MatchKind};

use crate::request_shield::{ShieldDirection, ShieldOutcome};
use crate::secret_shielding::ResolvedSecrets;

/// A compiled response-path rehydrator for one session.
///
/// Built once from the session's [`ResolvedSecrets`]; it shares the same
/// value↔placeholder map the request-path [`crate::request_shield::RequestShielder`]
/// uses, so a placeholder minted on the request path reverses to the exact
/// original secret value on the response path.
#[derive(Debug, Clone)]
pub struct ResponseRehydrator {
    automaton: Option<AhoCorasick>,
    /// Real secret value for each pattern, indexed in parallel with the
    /// automaton's pattern ids (the order placeholders were added).
    values: Vec<String>,
    /// The placeholder token for each pattern (kept for occurrence reporting;
    /// the event carries the neutral placeholder, never the real value).
    placeholders: Vec<String>,
    /// Length in bytes of the longest placeholder pattern; the streaming tail
    /// buffer must retain at least `max_placeholder_len - 1` trailing bytes so a
    /// placeholder split across a chunk boundary is still matched.
    max_placeholder_len: usize,
}

impl ResponseRehydrator {
    /// Build a rehydrator from the resolved secret set.
    ///
    /// Returns a no-op rehydrator (matches nothing) when there are no shielded
    /// values. The patterns are the **placeholders** and the replacements are the
    /// **real values** — the inverse of the request-path shielder.
    pub fn from_resolved(resolved: &ResolvedSecrets) -> Self {
        let map = resolved.placeholders();
        let mut placeholders: Vec<String> = Vec::new();
        let mut values: Vec<String> = Vec::new();
        // Walk the known values so the pairing is deterministic and stable; pull
        // each one's stable placeholder from the shared map.
        for kv in resolved.known_values() {
            if kv.value.is_empty() {
                continue;
            }
            let Some(placeholder) = map.get_placeholder(&kv.value) else {
                continue;
            };
            if placeholders.iter().any(|p| p == placeholder) {
                continue;
            }
            placeholders.push(placeholder.to_string());
            values.push(kv.value.clone());
        }

        let max_placeholder_len = placeholders.iter().map(|p| p.len()).max().unwrap_or(0);

        let automaton = if placeholders.is_empty() {
            None
        } else {
            // Placeholders are mutually non-overlapping opaque tokens; leftmost
            // longest is still the safe choice and keeps behavior identical to
            // the request path.
            AhoCorasick::builder()
                .match_kind(MatchKind::LeftmostLongest)
                .build(&placeholders)
                .ok()
        };

        Self {
            automaton,
            values,
            placeholders,
            max_placeholder_len,
        }
    }

    /// True when this rehydrator would never replace anything.
    pub fn is_noop(&self) -> bool {
        self.automaton.is_none()
    }

    /// The length in bytes of the longest placeholder token (0 for a no-op
    /// rehydrator). The streaming tail buffer is sized from this.
    pub fn max_placeholder_len(&self) -> usize {
        self.max_placeholder_len
    }

    /// Replace every placeholder occurrence in `data` with its real secret
    /// value, accumulating per-placeholder occurrence counts into `counts`
    /// (indexed in parallel with [`Self::placeholders`]).
    ///
    /// Returns `Some(replaced)` when at least one placeholder was found, `None`
    /// when the input is unchanged (so the caller can avoid an allocation/copy).
    fn rehydrate_into(&self, data: &[u8], counts: &mut [usize]) -> Option<Vec<u8>> {
        let automaton = self.automaton.as_ref()?;
        let mut result: Option<Vec<u8>> = None;
        let mut last_end = 0usize;
        for m in automaton.find_iter(data) {
            let pat = m.pattern().as_usize();
            counts[pat] += 1;
            let out = result.get_or_insert_with(Vec::new);
            out.extend_from_slice(&data[last_end..m.start()]);
            out.extend_from_slice(self.values[pat].as_bytes());
            last_end = m.end();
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
        let mut counts = vec![0usize; self.placeholders.len()];
        match self.rehydrate_into(data, &mut counts) {
            Some(replaced) => (replaced, self.outcome(&counts)),
            None => (data.to_vec(), ShieldOutcome::default()),
        }
    }

    /// Build a [`ShieldOutcome`] (response direction) from per-pattern counts.
    fn outcome(&self, counts: &[usize]) -> ShieldOutcome {
        let replacements = self
            .placeholders
            .iter()
            .zip(counts.iter())
            .filter(|(_, n)| **n > 0)
            .map(|(p, n)| (p.clone(), *n))
            .collect();
        ShieldOutcome { replacements }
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
            counts: vec![0usize; self.placeholders.len()],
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
    counts: Vec<usize>,
}

impl<'a> StreamingRehydrator<'a> {
    /// Feed the next chunk; returns the bytes safe to forward downstream now.
    ///
    /// Invariant: the returned bytes plus all future returns plus the final
    /// [`Self::finish`] output equal `rehydrate_bytes(concat(all chunks))`, so a
    /// placeholder split across any number of chunk boundaries is restored
    /// exactly once and non-placeholder bytes are never corrupted.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        if self.rehydrator.is_noop() {
            return chunk.to_vec();
        }
        self.pending.extend_from_slice(chunk);

        let automaton = match self.rehydrator.automaton.as_ref() {
            Some(a) => a,
            None => return std::mem::take(&mut self.pending),
        };

        // Apply every *complete* placeholder match found in the buffer (a fully
        // matched token will never grow, so it is always safe to rehydrate), and
        // emit the non-placeholder bytes between matches — but hold back a carry
        // tail of `max_placeholder_len - 1` bytes at the very end, because those
        // could be the prefix of a placeholder that completes in the next chunk.
        //
        // `keep` is the largest possible incomplete-placeholder prefix length.
        let keep = self.rehydrator.max_placeholder_len.saturating_sub(1);
        let safe_len = self.pending.len().saturating_sub(keep);

        let mut out: Vec<u8> = Vec::new();
        let mut cursor = 0usize;
        for m in automaton.find_iter(&self.pending) {
            // A complete match is safe to apply wherever it ends. (Matches are
            // non-overlapping and leftmost-longest, so applying it cannot
            // mis-handle a longer token.)
            let pat = m.pattern().as_usize();
            self.counts[pat] += 1;
            out.extend_from_slice(&self.pending[cursor..m.start()]);
            out.extend_from_slice(self.rehydrator.values[pat].as_bytes());
            cursor = m.end();
        }
        // Emit raw (non-placeholder) bytes only up to the safe cut point; retain
        // the tail (and anything after `cursor` past it) for the next chunk so a
        // straddling placeholder can still complete.
        let emit_upto = safe_len.max(cursor);
        if cursor < emit_upto {
            out.extend_from_slice(&self.pending[cursor..emit_upto]);
            cursor = emit_upto;
        }
        self.pending.drain(..cursor);
        out
    }

    /// Flush the carried tail at stream end: rehydrate any placeholder that
    /// completed exactly at the end of the stream and emit the remaining bytes.
    pub fn finish(mut self) -> (Vec<u8>, ShieldOutcome) {
        if self.rehydrator.is_noop() || self.pending.is_empty() {
            let outcome = self.rehydrator.outcome(&self.counts);
            return (std::mem::take(&mut self.pending), outcome);
        }
        let (rehydrated, tail_outcome) = self.rehydrator.rehydrate_bytes(&self.pending);
        // Fold the tail's counts into the running totals.
        for (placeholder, n) in tail_outcome.replacements {
            if let Some(idx) = self.rehydrator.placeholders.iter().position(|p| p == &placeholder) {
                self.counts[idx] += n;
            }
        }
        let outcome = self.rehydrator.outcome(&self.counts);
        (rehydrated, outcome)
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

    /// Placeholders in a complete (non-streaming) response body are restored to
    /// their real values before reaching the agent.
    #[test]
    fn test_response_rehydration_non_streaming() {
        let secret_a = "supersecret-db-password-1234";
        let secret_b = "sk-live-AAAA1111BBBB2222CCCC";
        let resolved = resolved_with_values(&[secret_a, secret_b]);
        let token_a = resolved.placeholders().get_placeholder(secret_a).unwrap().to_string();
        let token_b = resolved.placeholders().get_placeholder(secret_b).unwrap().to_string();

        let rehydrator = ResponseRehydrator::from_resolved(&resolved);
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
        let rehydrator = ResponseRehydrator::from_resolved(&resolved);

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
        let rehydrator = ResponseRehydrator::from_resolved(&resolved);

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
        let rehydrator = ResponseRehydrator::from_resolved(&resolved);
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
}
