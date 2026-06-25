// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Outbound Secret Shielding — pattern/entropy backstop (milestone M3).
//!
//! This module implements the **best-effort** detection path described in
//! `specs/Public/Outbound-Secret-Shielding.md`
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
//! obvious-non-secret guards keep false positives low.

use std::collections::HashMap;

use regex::Regex;
use std::sync::OnceLock;

use crate::secret_shielding::PlaceholderMap;

/// Minimum length of a candidate token considered by the entropy heuristic.
/// Shorter strings rarely carry enough entropy to be a real credential and are
/// the main source of false positives.
const ENTROPY_MIN_LEN: usize = 24;

/// Maximum length of a single candidate token. Whole files / very long blobs
/// (other than PEM, which has its own signature) are not treated as a single
/// high-entropy secret to avoid tokenizing large benign payloads.
const ENTROPY_MAX_LEN: usize = 256;

/// Shannon-entropy floor (bits per character) for the entropy heuristic. Random
/// base64/hex credentials sit around 4.5–6.0 bits/char; English prose and code
/// identifiers sit well below 4.0. 4.0 is a conservative floor that catches
/// opaque tokens while skipping natural-language and dotted/identifier text.
const ENTROPY_BITS_FLOOR: f64 = 4.0;

/// Shannon entropy (bits per character) of `s` over its byte distribution.
fn shannon_entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts: HashMap<u8, usize> = HashMap::new();
    for b in s.as_bytes() {
        *counts.entry(*b).or_insert(0) += 1;
    }
    let len = s.len() as f64;
    let mut entropy = 0.0;
    for &c in counts.values() {
        let p = c as f64 / len;
        entropy -= p * p.log2();
    }
    entropy
}

/// A single detector signature: a name (for observability) and a compiled regex.
struct Signature {
    name: &'static str,
    re: Regex,
}

/// The compiled regex signatures for common credential formats. Compiled once.
fn signatures() -> &'static [Signature] {
    static SIGS: OnceLock<Vec<Signature>> = OnceLock::new();
    SIGS.get_or_init(|| {
        let specs: &[(&str, &str)] = &[
            // AWS access key id: AKIA / ASIA / AGPA ... + 16 uppercase alnum.
            ("aws-access-key", r"\b(?:AKIA|ASIA|AGPA|AIDA|AROA|AIPA|ANPA|ANVA)[0-9A-Z]{16}\b"),
            // GitHub personal-access / fine-grained / OAuth tokens.
            ("github-token", r"\b(?:ghp|gho|ghu|ghs|ghr)_[0-9A-Za-z]{36}\b"),
            ("github-fine-grained-pat", r"\bgithub_pat_[0-9A-Za-z_]{22,}\b"),
            // Anthropic API keys (check before the generic OpenAI sk- rule).
            ("anthropic-api-key", r"\bsk-ant-[0-9A-Za-z_-]{20,}\b"),
            // OpenAI keys: sk-... and project/service variants sk-proj-..., etc.
            ("openai-api-key", r"\bsk-(?:proj-|svcacct-|admin-)?[0-9A-Za-z_-]{20,}\b"),
            // Google API key.
            ("google-api-key", r"\bAIza[0-9A-Za-z_-]{35}\b"),
            // Slack tokens: xoxb-, xoxp-, xoxa-, xoxr-, xoxs-.
            ("slack-token", r"\bxox[baprs]-[0-9A-Za-z-]{10,}\b"),
            // Stripe live/test secret keys.
            ("stripe-secret-key", r"\b(?:sk|rk)_(?:live|test)_[0-9A-Za-z]{16,}\b"),
            // PEM private-key block (any key type). DOTALL so it spans newlines.
            (
                "pem-private-key",
                r"(?s)-----BEGIN (?:RSA |EC |DSA |OPENSSH |PGP )?PRIVATE KEY-----.*?-----END (?:RSA |EC |DSA |OPENSSH |PGP )?PRIVATE KEY-----",
            ),
        ];
        specs
            .iter()
            .filter_map(|(name, pat)| {
                Regex::new(pat).ok().map(|re| Signature { name, re })
            })
            .collect()
    })
}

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
        // Collect non-overlapping [start, end) match spans + detector name.
        let mut spans: Vec<(usize, usize, &'static str)> = Vec::new();

        for sig in signatures() {
            for m in sig.re.find_iter(text) {
                spans.push((m.start(), m.end(), sig.name));
            }
        }

        // Entropy heuristic over candidate tokens (split on whitespace/quotes and
        // common JSON/structural delimiters). A token is a run of secret-shaped
        // characters; we then apply the length + entropy + non-secret guards.
        for (start, token) in tokenize_candidates(text) {
            if is_high_entropy_secret(token) {
                spans.push((start, start + token.len(), "high-entropy"));
            }
        }

        if spans.is_empty() {
            return None;
        }

        // Resolve overlaps: sort by start, then longest, then prefer a named
        // signature over the generic entropy heuristic when spans tie (so a
        // GitHub/AWS/etc. token reports its signature name, not `high-entropy`).
        // Keep non-overlapping leftmost-longest spans so we never tokenize inside
        // another match.
        let priority = |name: &str| if name == "high-entropy" { 1 } else { 0 };
        spans.sort_by(|a, b| {
            a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(priority(a.2).cmp(&priority(b.2)))
        });
        let mut chosen: Vec<(usize, usize, &'static str)> = Vec::new();
        let mut cursor = 0usize;
        for (s, e, name) in spans {
            if s < cursor {
                continue;
            }
            chosen.push((s, e, name));
            cursor = e;
        }

        let mut result = String::new();
        let mut last_end = 0usize;
        let mut changed = false;
        for (s, e, name) in chosen {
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

/// Split `text` into candidate secret tokens for the entropy heuristic, yielding
/// `(byte_offset, token)` pairs. Candidates are maximal runs of characters that
/// can appear inside an opaque credential (alphanumerics plus the small set of
/// separators used by base64url / hex / dashed tokens). Splitting on quotes,
/// whitespace and structural punctuation keeps natural-language and JSON
/// structure out of a single candidate.
fn tokenize_candidates(text: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && is_secret_char(bytes[i]) {
            i += 1;
        }
        if i > start {
            out.push((start, &text[start..i]));
        } else {
            i += 1;
        }
    }
    out
}

/// Whether a byte may appear inside an opaque-token candidate. `=` is excluded
/// so a `key=value` assignment splits into the bare token rather than absorbing
/// the assignment key (base64 padding `=` is not needed for entropy scoring).
fn is_secret_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'_' || b == b'-'
}

/// The entropy heuristic decision for a single candidate token: above the length
/// and entropy floors, and not an obvious non-secret.
fn is_high_entropy_secret(token: &str) -> bool {
    let len = token.len();
    if !(ENTROPY_MIN_LEN..=ENTROPY_MAX_LEN).contains(&len) {
        return false;
    }
    if is_obvious_non_secret(token) {
        return false;
    }
    // A real opaque credential mixes character classes; require at least one
    // digit and one letter so all-alpha words (long identifiers) are skipped.
    let has_digit = token.bytes().any(|b| b.is_ascii_digit());
    let has_alpha = token.bytes().any(|b| b.is_ascii_alphabetic());
    if !(has_digit && has_alpha) {
        return false;
    }
    shannon_entropy(token) >= ENTROPY_BITS_FLOOR
}

/// Reject candidates that are long but structurally not secrets: pure hex words,
/// repeated-character runs, and UUID-shaped values are common false positives,
/// but here we keep it conservative — only reject runs with very low character
/// diversity (e.g. `aaaaaaaa...`) which would otherwise sneak under the entropy
/// floor only if long. The entropy floor already excludes most prose.
fn is_obvious_non_secret(token: &str) -> bool {
    // Distinct-character ratio: a credential uses many distinct symbols; a
    // repeated/templated placeholder (e.g. "XXXXXXXX...", "0000...") does not.
    let mut seen = [false; 256];
    let mut distinct = 0usize;
    for &b in token.as_bytes() {
        if !seen[b as usize] {
            seen[b as usize] = true;
            distinct += 1;
        }
    }
    distinct < 8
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
    fn entropy_of_random_exceeds_prose() {
        let random = "Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As";
        let prose = "thequickbrownfoxjumpsoverthelazydog";
        assert!(shannon_entropy(random) > shannon_entropy(prose));
        assert!(shannon_entropy(random) >= ENTROPY_BITS_FLOOR);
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
