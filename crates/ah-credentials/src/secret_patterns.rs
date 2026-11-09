// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Detectors for secrets embedded in free text: the pattern/entropy backstop of
//! Outbound Secret Shielding (`specs/Outbound-Secret-Shielding.md`, "Detection
//! model → Pattern / entropy backstop"), shared with the daemon's response
//! masking (`specs/Sensitive-Data-Sources.md` § "Masking").
//!
//! Two complementary signals find **undeclared** secrets:
//!
//! - **Regex signatures** for well-known credential formats (AWS access keys,
//!   GitHub tokens, OpenAI/Anthropic keys, Google API keys, Slack tokens, Stripe
//!   keys, PEM private-key blocks). A signature hit is high-confidence on its own.
//! - **A Shannon-entropy heuristic** for long, high-entropy opaque tokens that
//!   match no signature but "look like" a secret.
//!
//! [`find_secret_spans`] is exactly the detection the LLM proxy's backstop
//! tokenizes (`llm_api_proxy::pattern_backstop`). [`find_assigned_secret_spans`]
//! adds the values of `password = …`-style assignments, which carry too little
//! entropy for the heuristic; the proxy does not use it (a false positive there
//! changes what the model sees), the history masking does (a false positive
//! there only hides a value until step-up).
//!
//! Detection is inherently incomplete and may false-positive. Callers treat it
//! as defence in depth, never as a guarantee.

use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;

/// Minimum length of a candidate token considered by the entropy heuristic.
/// Shorter strings rarely carry enough entropy to be a real credential and are
/// the main source of false positives.
pub const ENTROPY_MIN_LEN: usize = 24;

/// Maximum length of a single candidate token. Whole files / very long blobs
/// (other than PEM, which has its own signature) are not treated as a single
/// high-entropy secret to avoid tokenizing large benign payloads.
pub const ENTROPY_MAX_LEN: usize = 256;

/// Shannon-entropy floor (bits per character) for the entropy heuristic. Random
/// base64/hex credentials sit around 4.5–6.0 bits/char; English prose and code
/// identifiers sit well below 4.0. 4.0 is a conservative floor that catches
/// opaque tokens while skipping natural-language and dotted/identifier text.
pub const ENTROPY_BITS_FLOOR: f64 = 4.0;

/// The detector name the entropy heuristic reports.
pub const HIGH_ENTROPY_DETECTOR: &str = "high-entropy";

/// The detector name of a `password = …`-style assignment value.
pub const ASSIGNED_SECRET_DETECTOR: &str = "assigned-secret";

/// One detected secret: the byte range `[start, end)` in the scanned text and
/// the detector that fired. It never owns the secret value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecretSpan {
    pub start: usize,
    pub end: usize,
    /// A signature name (`aws-access-key`, `pem-private-key`, …),
    /// [`HIGH_ENTROPY_DETECTOR`] or [`ASSIGNED_SECRET_DETECTOR`].
    pub detector: &'static str,
}

/// Shannon entropy (bits per character) of `s` over its byte distribution.
pub fn shannon_entropy(s: &str) -> f64 {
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
            .filter_map(|(name, pat)| Regex::new(pat).ok().map(|re| Signature { name, re }))
            .collect()
    })
}

/// The `password = …` / `"api_key": "…"` assignment pattern: a secret-naming
/// key, an optional closing quote, `=` or `:`, an optional opening quote, and the
/// value up to the next whitespace, quote or delimiter. Group 1 is the value.
fn assignment_pattern() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(?:password|passwd|passphrase|pwd|secret|client[_-]?secret|api[_-]?key|access[_-]?token|auth[_-]?token|token)["']?\s*[:=]\s*["']?([^\s"'`,;<>\[\]]{4,})"#,
        )
        .ok()
    })
    .as_ref()
}

/// Every signature and entropy hit in `text`, overlaps resolved: leftmost
/// first, then longest, and a named signature wins over the entropy heuristic
/// when two spans tie, so a GitHub token reports `github-token`, not
/// `high-entropy`. The spans never overlap and are in ascending order.
pub fn find_secret_spans(text: &str) -> Vec<SecretSpan> {
    let mut spans: Vec<SecretSpan> = Vec::new();
    for sig in signatures() {
        for m in sig.re.find_iter(text) {
            spans.push(SecretSpan {
                start: m.start(),
                end: m.end(),
                detector: sig.name,
            });
        }
    }
    // Entropy heuristic over candidate tokens (split on whitespace/quotes and
    // common JSON/structural delimiters).
    for (start, token) in tokenize_candidates(text) {
        if is_high_entropy_secret(token) {
            spans.push(SecretSpan {
                start,
                end: start + token.len(),
                detector: HIGH_ENTROPY_DETECTOR,
            });
        }
    }
    resolve_overlaps(spans)
}

/// [`find_secret_spans`] plus the values of secret-naming assignments
/// (`password = hunter2`, `"api_key": "…"`), overlaps resolved the same way.
///
/// Meant for text a person reads (history masking), so it also drops the
/// entropy heuristic's hits that are hyphenated or slashed **phrases**
/// ([`looks_like_phrase`]): `use-the-new-loader-for-v2-builds` or a URL path is
/// long and varied enough to clear the entropy floor, and masking it would
/// hide ordinary prose. Named signatures are never dropped.
pub fn find_assigned_secret_spans(text: &str) -> Vec<SecretSpan> {
    let mut spans: Vec<SecretSpan> = find_secret_spans(text)
        .into_iter()
        .filter(|span| {
            span.detector != HIGH_ENTROPY_DETECTOR
                || !looks_like_phrase(&text[span.start..span.end])
        })
        .collect();
    if let Some(re) = assignment_pattern() {
        for captures in re.captures_iter(text) {
            if let Some(value) = captures.get(1) {
                spans.push(SecretSpan {
                    start: value.start(),
                    end: value.end(),
                    detector: ASSIGNED_SECRET_DETECTOR,
                });
            }
        }
    }
    resolve_overlaps(spans)
}

/// Keep non-overlapping leftmost-longest spans, preferring a named detector
/// over the generic heuristics on ties.
fn resolve_overlaps(mut spans: Vec<SecretSpan>) -> Vec<SecretSpan> {
    let priority = |name: &str| match name {
        HIGH_ENTROPY_DETECTOR => 1,
        ASSIGNED_SECRET_DETECTOR => 2,
        _ => 0,
    };
    spans.sort_by(|a, b| {
        a.start
            .cmp(&b.start)
            .then(b.end.cmp(&a.end))
            .then(priority(a.detector).cmp(&priority(b.detector)))
    });
    let mut chosen: Vec<SecretSpan> = Vec::new();
    let mut cursor = 0usize;
    for span in spans {
        if span.start < cursor {
            continue;
        }
        cursor = span.end;
        chosen.push(span);
    }
    chosen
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
/// Every accepted byte is ASCII, so token boundaries are character boundaries.
fn is_secret_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'_' || b == b'-'
}

/// The entropy heuristic decision for a single candidate token: above the length
/// and entropy floors, and not an obvious non-secret.
pub fn is_high_entropy_secret(token: &str) -> bool {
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

/// Whether an entropy candidate is a phrase of words rather than an opaque
/// token: split on `-`, `_`, `/` and `+`, it has at least three segments, and
/// at least three quarters of them are words (only letters) or numbers (only
/// digits). Random credentials mix letters and digits within their segments;
/// slugs, identifiers and URL paths keep them apart.
pub fn looks_like_phrase(token: &str) -> bool {
    let segments: Vec<&str> = token
        .split(['-', '_', '/', '+'])
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.len() < 3 {
        return false;
    }
    let wordlike = segments
        .iter()
        .filter(|segment| {
            segment.bytes().all(|b| b.is_ascii_alphabetic())
                || segment.bytes().all(|b| b.is_ascii_digit())
        })
        .count();
    wordlike * 4 >= segments.len() * 3
}

/// Reject candidates with very low character diversity (e.g. `aaaaaaaa...`,
/// `XXXXXXXX...`, `0000...`), which are templated placeholders, not secrets.
fn is_obvious_non_secret(token: &str) -> bool {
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

    fn detected<'a>(text: &'a str, spans: &[SecretSpan]) -> Vec<(&'a str, &'static str)> {
        spans.iter().map(|s| (&text[s.start..s.end], s.detector)).collect()
    }

    #[test]
    fn entropy_of_random_exceeds_prose() {
        let random = "Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As";
        let prose = "thequickbrownfoxjumpsoverthelazydog";
        assert!(shannon_entropy(random) > shannon_entropy(prose));
        assert!(shannon_entropy(random) >= ENTROPY_BITS_FLOOR);
    }

    #[test]
    fn a_signature_wins_over_the_entropy_heuristic_on_the_same_span() {
        let text = "use ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8 now";
        let spans = find_secret_spans(text);
        assert_eq!(
            detected(text, &spans),
            vec![("ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8", "github-token")]
        );
    }

    #[test]
    fn prose_and_short_tokens_are_not_secrets() {
        for text in [
            "You are a helpful assistant that writes clean Rust code.",
            "version 1.2.3 build number 42 short=abcd1234",
            "Please refactor the function handleRequestBodyStream today.",
        ] {
            assert!(find_secret_spans(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn assignments_mask_low_entropy_passwords_without_their_keys() {
        let text = r#"login with password = hunter2 and "api_key": "abc-def" please"#;
        let spans = find_assigned_secret_spans(text);
        assert_eq!(
            detected(text, &spans),
            vec![
                ("hunter2", ASSIGNED_SECRET_DETECTOR),
                ("abc-def", ASSIGNED_SECRET_DETECTOR)
            ]
        );
        assert!(
            find_secret_spans(text).is_empty(),
            "the backstop set has no assignment detector"
        );
    }

    /// The shared assignment detector feeds history masking, traffic
    /// redaction and agent activity, so a key that merely *contains* a
    /// secret word after a qualifier is not an assignment to it: a token
    /// budget, a pagination cursor, a boolean flag or a code expression must
    /// survive verbatim. (The recorder's telemetry shield adds its own,
    /// narrower match for `GITHUB_TOKEN=…`-shaped environment assignments;
    /// see `ah_recorder::telemetry::recorder_telemetry_shield`.)
    #[test]
    fn qualified_names_that_are_not_secret_assignments_stay_unmasked() {
        for text in [
            "max_token: 4096",
            "next_token=abcd1234",
            "has_secret: true",
            "is_password=false",
            "use_api_key: false",
            "let page_token = resp.next();",
        ] {
            let spans = find_assigned_secret_spans(text);
            assert!(
                spans.is_empty(),
                "{text:?} masked as {:?}",
                detected(text, &spans)
            );
        }
    }

    #[test]
    fn hyphenated_phrases_are_not_masked_but_opaque_tokens_are() {
        let phrase = "SDS5-SENTINEL-the-archive-key-is-ochre-heron-42";
        assert!(
            is_high_entropy_secret(phrase),
            "the backstop alone flags it"
        );
        assert!(looks_like_phrase(phrase));
        assert!(find_assigned_secret_spans(phrase).is_empty());
        for text in [
            "see /docs/2024/10/how-the-async-runtime-schedules-tasks for details",
            "branch fix-the-flaky-history-sidebar-test-on-macos-14 merged",
        ] {
            assert!(find_assigned_secret_spans(text).is_empty(), "{text}");
        }
        for secret in [
            "Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As",
            "aB3x9KqLm2Zp8Wq4/Rt7Yu1Io0Pa5Sd6+Fg3Hj",
            "k9F2-xQ7z-Lm4P-w8Rt-Zp3Q-v6Bn-2Yc",
        ] {
            let spans = find_assigned_secret_spans(secret);
            assert_eq!(spans.len(), 1, "{secret}");
            assert!(!looks_like_phrase(secret), "{secret}");
        }
    }

    #[test]
    fn spans_never_overlap_and_are_ordered() {
        let text = "token=sk-proj-AAAABBBBCCCCDDDDEEEEFFFF1234 and AKIAIOSFODNN7EXAMPLE";
        let spans = find_assigned_secret_spans(text);
        assert!(!spans.is_empty());
        for pair in spans.windows(2) {
            assert!(pair[0].end <= pair[1].start, "{spans:?}");
        }
        assert_eq!(
            detected(text, &spans),
            vec![
                ("sk-proj-AAAABBBBCCCCDDDDEEEEFFFF1234", "openai-api-key"),
                ("AKIAIOSFODNN7EXAMPLE", "aws-access-key")
            ]
        );
    }
}
