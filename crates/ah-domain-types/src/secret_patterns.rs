// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Detectors for credential-shaped text that must never be indexed or shown.
//!
//! One detector set serves two consumers, so they cannot drift apart
//! (`specs/Encrypted-Chat-History-Database.md` § Known Defects item 4, fixed
//! by milestone SDS1):
//!
//! - the chat-history blind-index tokenizer
//!   (`ah_local_db::chat_history::tokenize_words`), which blanks every match
//!   before splitting text into words, so no secret becomes a searchable token;
//! - masking (`ah_rest_api_contract::redaction`), which replaces every match
//!   with a typed placeholder.
//!
//! Recognized shapes:
//!
//! | Kind | Shape | Reference |
//! | ---- | ----- | --------- |
//! | [`SecretKind::AnthropicKey`] | `sk-ant-…` | <https://docs.anthropic.com/en/api/overview#authentication> |
//! | [`SecretKind::OpenAiKey`] | `sk-…`, including `sk-proj-…` and `sk-svcacct-…` | <https://platform.openai.com/docs/api-reference/authentication> |
//! | [`SecretKind::XaiKey`] | `xai-…` | <https://docs.x.ai/docs/overview> |
//! | [`SecretKind::Jwt`] | `eyJ….eyJ….…` (JWS compact serialization) | RFC 7515 §7.1, RFC 7519 |
//! | [`SecretKind::PemBlock`] | `-----BEGIN …-----` through `-----END …-----` | RFC 7468 |
//!
//! Each key shape requires a minimum length after its prefix, so ordinary
//! hyphenated words (`sk-learn`, `xai-grok`) are not treated as secrets, and a
//! word boundary before the prefix, so `disk-…` or `taxi-…` never match. A
//! PEM block without its `END` line (a truncated paste) is matched through the
//! end of its base64 body. Detection is best-effort: an unknown key format is
//! not recognized.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

/// The kind of a detected secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretKind {
    /// An Anthropic API key (`sk-ant-…`).
    AnthropicKey,
    /// An OpenAI-style secret key (`sk-…`).
    OpenAiKey,
    /// An xAI API key (`xai-…`).
    XaiKey,
    /// A JSON Web Token (`eyJ….eyJ….…`).
    Jwt,
    /// A PEM-encoded block (`-----BEGIN …-----`), private keys included.
    PemBlock,
}

impl SecretKind {
    /// A short, stable name for placeholders and diagnostics.
    pub const fn label(self) -> &'static str {
        match self {
            Self::AnthropicKey => "anthropic-key",
            Self::OpenAiKey => "openai-key",
            Self::XaiKey => "xai-key",
            Self::Jwt => "jwt",
            Self::PemBlock => "pem-block",
        }
    }
}

/// One detected secret: its kind and its byte range in the scanned text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretMatch {
    /// What was found.
    pub kind: SecretKind,
    /// Where, as a byte range (always on `char` boundaries).
    pub range: Range<usize>,
}

/// Patterns in priority order: when two matches overlap, the earlier pattern's
/// kind is reported and the union of both ranges is covered.
static PATTERNS: LazyLock<Vec<(SecretKind, Regex)>> = LazyLock::new(|| {
    [
        (
            SecretKind::PemBlock,
            // A complete block, or a block cut off before its END line.
            r"(?s)-----BEGIN [A-Z0-9 ]{1,64}-----(?:.*?-----END [A-Z0-9 ]{1,64}-----|[A-Za-z0-9+/=\r\n\t ]*)",
        ),
        (SecretKind::AnthropicKey, r"\bsk-ant-[A-Za-z0-9_\-]{16,}"),
        (SecretKind::OpenAiKey, r"\bsk-[A-Za-z0-9_\-]{20,}"),
        (SecretKind::XaiKey, r"\bxai-[A-Za-z0-9]{20,}"),
        (
            SecretKind::Jwt,
            r"\beyJ[A-Za-z0-9_\-]{8,}\.eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]*",
        ),
    ]
    .into_iter()
    .map(|(kind, pattern)| {
        (
            kind,
            Regex::new(pattern).expect("secret detector patterns are valid regular expressions"),
        )
    })
    .collect()
});

/// Every secret in `text`, sorted by position, with overlapping matches merged.
pub fn find_secrets(text: &str) -> Vec<SecretMatch> {
    let mut found: Vec<(usize, SecretMatch)> = Vec::new();
    for (priority, (kind, regex)) in PATTERNS.iter().enumerate() {
        for m in regex.find_iter(text) {
            found.push((
                priority,
                SecretMatch {
                    kind: *kind,
                    range: m.range(),
                },
            ));
        }
    }
    found.sort_by_key(|(priority, m)| (m.range.start, *priority));

    let mut merged: Vec<(usize, SecretMatch)> = Vec::with_capacity(found.len());
    for (priority, next) in found {
        match merged.last_mut() {
            Some((last_priority, last)) if next.range.start < last.range.end => {
                last.range.end = last.range.end.max(next.range.end);
                if priority < *last_priority {
                    *last_priority = priority;
                    last.kind = next.kind;
                }
            }
            _ => merged.push((priority, next)),
        }
    }
    merged.into_iter().map(|(_, m)| m).collect()
}

/// Whether `text` contains any recognized secret.
pub fn contains_secret(text: &str) -> bool {
    PATTERNS.iter().any(|(_, regex)| regex.is_match(text))
}

/// `text` with every secret replaced by `replacement(kind)`. Borrowed when
/// nothing matched.
pub fn replace_secrets<'a>(
    text: &'a str,
    replacement: impl Fn(SecretKind) -> Cow<'static, str>,
) -> Cow<'a, str> {
    let matches = find_secrets(text);
    if matches.is_empty() {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for m in matches {
        out.push_str(&text[cursor..m.range.start]);
        out.push_str(&replacement(m.kind));
        cursor = m.range.end;
    }
    out.push_str(&text[cursor..]);
    Cow::Owned(out)
}

/// `text` with every secret replaced by a single space, so the words around it
/// stay separate and no part of the secret survives tokenization.
pub fn blank_secrets(text: &str) -> Cow<'_, str> {
    replace_secrets(text, |_| Cow::Borrowed(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Invented fixtures in the documented shapes; none is a real credential.
    const ANTHROPIC: &str = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-AbCdEf";
    const OPENAI: &str = "sk-abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRST1234";
    const OPENAI_PROJECT: &str = "sk-proj-Ab3dEf6hIj9kLmN0pQrStUvWxYz_0123456789";
    const XAI: &str = "xai-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
    const JWT: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJmaXh0dXJlIn0.c2lnbmF0dXJlLWZpeHR1cmU";
    const PEM: &str = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\nZmFrZS1maXh0dXJlLWtleQ==\n-----END PRIVATE KEY-----";

    fn kinds(text: &str) -> Vec<SecretKind> {
        find_secrets(text).into_iter().map(|m| m.kind).collect()
    }

    #[test]
    fn recognizes_every_documented_shape() {
        assert_eq!(kinds(ANTHROPIC), vec![SecretKind::AnthropicKey]);
        assert_eq!(kinds(OPENAI), vec![SecretKind::OpenAiKey]);
        assert_eq!(kinds(OPENAI_PROJECT), vec![SecretKind::OpenAiKey]);
        assert_eq!(kinds(XAI), vec![SecretKind::XaiKey]);
        assert_eq!(kinds(JWT), vec![SecretKind::Jwt]);
        assert_eq!(kinds(PEM), vec![SecretKind::PemBlock]);
    }

    #[test]
    fn matches_cover_the_whole_secret_in_running_text() {
        for secret in [ANTHROPIC, OPENAI, XAI, JWT, PEM] {
            let text = format!("before {secret} after");
            let found = find_secrets(&text);
            assert_eq!(found.len(), 1, "{text}");
            assert_eq!(&text[found[0].range.clone()], secret);
            assert_eq!(blank_secrets(&text), "before   after");
        }
    }

    #[test]
    fn a_truncated_pem_block_is_matched_through_its_body() {
        let text = "key: -----BEGIN RSA PRIVATE KEY-----\nMIIBOgIBAAJBAKj34GkxFhD90vcNLYLInFEX\n6Ppy1tPf9Cnzj4p4WGeKLs1Pt8Qu";
        let found = find_secrets(text);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, SecretKind::PemBlock);
        assert_eq!(found[0].range.end, text.len());
    }

    #[test]
    fn ordinary_words_are_not_secrets() {
        for benign in [
            "sk-learn is a library",
            "disk-encryption-for-everyone-and-more",
            "xai-grok model",
            "taxi-AbCdEfGhIjKlMnOpQrStUvWxYz",
            "eyJ alone",
            "-----BEGIN-----",
        ] {
            assert!(find_secrets(benign).is_empty(), "{benign}");
            assert!(!contains_secret(benign), "{benign}");
            assert!(matches!(blank_secrets(benign), Cow::Borrowed(_)));
        }
    }

    #[test]
    fn overlapping_matches_merge_and_keep_the_higher_priority_kind() {
        let found = find_secrets(ANTHROPIC);
        assert_eq!(found.len(), 1, "sk-ant- is also an sk- shape: {found:?}");
        assert_eq!(found[0].kind, SecretKind::AnthropicKey);
        assert_eq!(found[0].range, 0..ANTHROPIC.len());
    }

    #[test]
    fn replace_secrets_uses_the_kind() {
        let text = format!("a {XAI} b {JWT}");
        let out = replace_secrets(&text, |kind| Cow::Owned(format!("[{}]", kind.label())));
        assert_eq!(out, "a [xai-key] b [jwt]");
    }
}
