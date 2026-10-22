// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Outbound Secret Shielding — pattern/entropy backstop (milestone M3).
//!
//! This module implements the **best-effort** detection path described in
//! `specs/Outbound-Secret-Shielding.md`
//! ("Detection model → Pattern / entropy backstop"): a detect-secrets-style
//! detector scans outbound request bodies for **undeclared** secrets that the
//! known-value manifest (M1) does not cover. Detection has two complementary
//! signals:
//!
//! - **Regex signatures** for well-known credential formats (AWS access keys,
//!   GitHub tokens, OpenAI/Anthropic keys, Google API keys, Slack tokens, PEM
//!   private-key blocks, ...). A signature hit is high-confidence on its own.
//! - **A Shannon-entropy heuristic** for long, high-entropy opaque tokens that
//!   do not match a known signature but "look like" a secret (random-looking
//!   alphanumeric strings above a length and entropy floor).
//!
//! On a hit above the confidence threshold the backstop mints a placeholder via
//! the **shared session [`PlaceholderMap`]** (so the value↔placeholder pair
//! round-trips through the same map M1/M2 use), tokenizes that occurrence in the
//! request, and reports a [`PatternHit`] so the caller can emit a promotable
//! detection event — carrying only the neutral placeholder, never the raw value.
//!
//! Pattern detection is inherently incomplete and may false-positive; it never
//! replaces the known-value path. A length/entropy floor and a set of
//! obvious-non-secret guards keep false positives low. The detectors live in
//! `ah_credentials::secret_patterns`, shared with the daemon's history masking
//! (`specs/Sensitive-Data-Sources.md` § "Masking").

use std::collections::HashMap;

use ah_credentials::secret_patterns::find_secret_spans;

use crate::secret_shielding::PlaceholderMap;

/// A single pattern-backstop detection in an outbound body.
///
/// Carries the neutral placeholder and the detector name so the caller can emit
/// a promotable detection event. It **never** carries the raw secret value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternHit {
    /// Detector that fired: a signature name (e.g. `aws-access-key`) or
    /// `high-entropy` for the entropy heuristic.
    pub detector: String,
    /// Neutral placeholder token minted for the detected value. Safe to record.
    pub placeholder: String,
    /// Number of occurrences of this value tokenized in the body.
    pub occurrences: usize,
}

/// Outcome of running the pattern backstop over one outbound body.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackstopOutcome {
    /// One entry per distinct undeclared value that was detected and tokenized.
    pub hits: Vec<PatternHit>,
}

impl BackstopOutcome {
    /// True when nothing was detected.
    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    /// Total occurrences tokenized across all hits.
    pub fn total_occurrences(&self) -> usize {
        self.hits.iter().map(|h| h.occurrences).sum()
    }
}

/// The pattern/entropy backstop detector.
///
/// Stateless apart from the compiled signatures; the mutable session state (the
/// value↔placeholder map and already-known values) is passed in per call so the
/// backstop shares the same [`PlaceholderMap`] as the M1/M2 transform.
#[derive(Debug, Default, Clone)]
pub struct PatternBackstop {
    _private: (),
}

impl PatternBackstop {
    /// Create the backstop detector.
    pub fn new() -> Self {
        Self::default()
    }

    /// Scan one substring leaf for secrets, recording detections (value →
    /// placeholder) into `map` and accumulating per-placeholder counts.
    ///
    /// Returns `Some(rewritten)` when at least one secret was tokenized in
    /// `text`, `None` when the text is unchanged. `known` is the set of declared
    /// known values: any candidate already covered by the M1 known-value path is
    /// skipped here (the known-value transform owns it).
    fn scan_str(
        &self,
        text: &str,
        known: &[String],
        map: &mut PlaceholderMap,
        counts: &mut HashMap<String, (String, usize)>,
    ) -> Option<String> {
        // Signature and entropy hits, already resolved to non-overlapping
        // leftmost-longest spans by the shared detector
        // (`ah_credentials::secret_patterns`), so we never tokenize inside
        // another match.
        let chosen = find_secret_spans(text);
        if chosen.is_empty() {
            return None;
        }

        let mut result = String::new();
        let mut last_end = 0usize;
        let mut changed = false;
        for span in chosen {
            let (s, e, name) = (span.start, span.end, span.detector);
            let value = &text[s..e];
            // Skip anything already covered by the declared known-value path.
            if known.iter().any(|k| k == value) {
                continue;
            }
            let placeholder = map.placeholder_for(value);
            result.push_str(&text[last_end..s]);
            result.push_str(&placeholder);
            last_end = e;
            changed = true;
            let entry = counts.entry(placeholder.clone()).or_insert((name.to_string(), 0));
            entry.1 += 1;
        }

        if !changed {
            return None;
        }
        result.push_str(&text[last_end..]);
        Some(result)
    }

    /// Recursively scan every string leaf of `value`, tokenizing detected
    /// secrets in place.
    fn scan_value(
        &self,
        value: &mut serde_json::Value,
        known: &[String],
        map: &mut PlaceholderMap,
        counts: &mut HashMap<String, (String, usize)>,
    ) {
        match value {
            serde_json::Value::String(s) => {
                if let Some(rewritten) = self.scan_str(s, known, map, counts) {
                    *s = rewritten;
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    self.scan_value(item, known, map, counts);
                }
            }
            serde_json::Value::Object(obj) => {
                for (_k, v) in obj.iter_mut() {
                    self.scan_value(v, known, map, counts);
                }
            }
            _ => {}
        }
    }

    /// Scan a parsed provider request body in place for undeclared secrets,
    /// minting a placeholder in `map` for each detected value and tokenizing
    /// every occurrence. `known` is the declared known-value set (already owned
    /// by the M1 transform; the backstop skips those).
    pub fn scan_json(
        &self,
        body: &mut serde_json::Value,
        known: &[String],
        map: &mut PlaceholderMap,
    ) -> BackstopOutcome {
        let mut counts: HashMap<String, (String, usize)> = HashMap::new();
        self.scan_value(body, known, map, &mut counts);
        let hits = counts
            .into_iter()
            .map(|(placeholder, (detector, occurrences))| PatternHit {
                detector,
                placeholder,
                occurrences,
            })
            .collect();
        BackstopOutcome { hits }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(body: &mut serde_json::Value) -> (BackstopOutcome, PlaceholderMap) {
        let backstop = PatternBackstop::new();
        let mut map = PlaceholderMap::new();
        let outcome = backstop.scan_json(body, &[], &mut map);
        (outcome, map)
    }

    #[test]
    fn detects_aws_github_openai_google_slack_pem_signatures() {
        let cases: &[&str] = &[
            "AKIAIOSFODNN7EXAMPLE",
            "ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8",
            "sk-ant-api03-AAAABBBBCCCCDDDDEEEEFFFF",
            "sk-proj-AAAABBBBCCCCDDDDEEEEFFFF1234",
            "AIzaSyA1234567890abcdefghijklmnopqrstuvw",
            "xoxb-1234567890-ABCDEFGHIJKLMNOP",
        ];
        for raw in cases {
            let mut body =
                serde_json::json!({ "messages": [ { "content": format!("use {raw} now") } ] });
            let (outcome, map) = scan(&mut body);
            assert!(!outcome.is_empty(), "no detection for {raw}");
            let serialized = serde_json::to_string(&body).unwrap();
            assert!(
                !serialized.contains(raw),
                "raw secret leaked for {raw}: {serialized}"
            );
            // The minted placeholder reverses back to the original value.
            let hit = &outcome.hits[0];
            assert_eq!(map.value_for(&hit.placeholder), Some(*raw));
        }
    }

    #[test]
    fn detects_high_entropy_token_without_signature() {
        // A random base64url-ish token that matches no signature but is long and
        // high-entropy.
        let token = "Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As";
        let mut body = serde_json::json!({ "content": format!("token={token}") });
        let (outcome, map) = scan(&mut body);
        assert!(!outcome.is_empty(), "high-entropy token not detected");
        assert_eq!(outcome.hits[0].detector, "high-entropy");
        assert_eq!(map.value_for(&outcome.hits[0].placeholder), Some(token));
    }

    #[test]
    fn does_not_flag_prose_or_short_tokens() {
        // Natural language, identifiers, and short tokens must not be tokenized.
        let benign = serde_json::json!({
            "system": "You are a helpful assistant that writes clean Rust code.",
            "messages": [
                { "content": "Please refactor the function handleRequestBodyStream today." },
                { "content": "version 1.2.3 build number 42 short=abcd1234" }
            ]
        });
        let original = benign.clone();
        let mut body = benign;
        let (outcome, _map) = scan(&mut body);
        assert!(
            outcome.is_empty(),
            "false positive on benign text: {:?}",
            outcome
        );
        assert_eq!(body, original, "benign body was mutated");
    }

    #[test]
    fn skips_value_already_declared_known() {
        // A signature-shaped value that is already a declared known value is left
        // for the M1 path (the backstop must not double-tokenize it).
        let known_secret = "AKIAIOSFODNN7EXAMPLE".to_string();
        let backstop = PatternBackstop::new();
        let mut map = PlaceholderMap::new();
        let mut body = serde_json::json!({ "content": format!("key {known_secret}") });
        let outcome = backstop.scan_json(&mut body, std::slice::from_ref(&known_secret), &mut map);
        assert!(
            outcome.is_empty(),
            "backstop tokenized a declared known value"
        );
        // Body is unchanged by the backstop (M1 owns the replacement).
        assert!(serde_json::to_string(&body).unwrap().contains(&known_secret));
    }

    #[test]
    fn same_value_gets_stable_placeholder_across_occurrences() {
        let token = "ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8";
        let mut body = serde_json::json!({
            "messages": [
                { "content": format!("first {token}") },
                { "content": format!("again {token}") }
            ]
        });
        let (outcome, _map) = scan(&mut body);
        assert_eq!(outcome.hits.len(), 1, "distinct value count");
        assert_eq!(outcome.hits[0].occurrences, 2, "both occurrences tokenized");
    }
}
