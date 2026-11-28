// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Masking of credential-shaped text in the custody service's content
//! responses.
//!
//! The custody service "answers queries ... with results that are masked"
//! (`specs/Sensitive-Store-Key-Custody.md` § Tier 1). The authoritative
//! detector set is `ah_domain_types::secret_patterns`, which SDS6's server-side
//! masking (`data_access/masking.rs`) and the chat-history blind-index
//! tokenizer already share so they cannot drift
//! (`specs/Encrypted-Chat-History-Database.md` § Known Defects item 4).
//!
//! That detector set lives in a crate whose dependency closure (chrono,
//! chrono-tz, schemars, validator, …) is far too heavy to pull into this
//! foundational crate, so this is a focused masker that recognizes the same
//! documented credential *shapes* for the custody response path. It is kept
//! deliberately small and prefix-driven; the shared detector set remains the
//! source of truth, and the production custody service should compose it at the
//! integration layer (or that set should be extracted to a leaf crate both can
//! share). See the crate's Outstanding Tasks.
//!
//! Recognized shapes (mirroring `ah_domain_types::secret_patterns`):
//!
//! | Kind | Shape | Reference |
//! | ---- | ----- | --------- |
//! | Anthropic key | `sk-ant-…` | <https://docs.anthropic.com/en/api/overview#authentication> |
//! | OpenAI key | `sk-…` (incl. `sk-proj-…`, `sk-svcacct-…`) | <https://platform.openai.com/docs/api-reference/authentication> |
//! | xAI key | `xai-…` | <https://docs.x.ai/docs/overview> |
//! | JWT | `eyJ….eyJ….…` (JWS compact serialization) | RFC 7515 §7.1 |
//! | PEM block | `-----BEGIN …-----` … `-----END …-----` | RFC 7468 |

/// The minimum number of characters after a key prefix for it to count as a
/// secret, so ordinary hyphenated words (`sk-learn`, `xai-grok`) are not
/// masked. Mirrors the min-length rule in `ah_domain_types::secret_patterns`.
const MIN_KEY_BODY: usize = 16;

/// The credential key prefixes this masker recognizes, longest first so
/// `sk-ant-` is tried before `sk-`.
const KEY_PREFIXES: [&str; 3] = ["sk-ant-", "sk-", "xai-"];

/// `text` with every recognized secret replaced by a typed placeholder. The
/// placeholder names the kind, never any part of the secret.
pub fn mask(text: &str) -> String {
    // PEM blocks first: a multi-line region from a BEGIN line to its END line.
    let text = mask_pem_blocks(text);
    // Then token-level key and JWT shapes.
    mask_tokens(&text)
}

/// Whether `text` contains any recognized secret. Used to assert, in tests,
/// that a masked response really removed the secret.
pub fn contains_secret(text: &str) -> bool {
    mask(text) != text
}

fn mask_pem_blocks(text: &str) -> String {
    const BEGIN: &str = "-----BEGIN ";
    let Some(start) = text.find(BEGIN) else {
        return text.to_string();
    };
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..start]);
    let rest = &text[start..];
    // The block runs through its matching END line, or to the end of the text
    // for a truncated paste.
    let end = rest
        .find("-----END ")
        .and_then(|e| rest[e..].find("-----").map(|close| e + close + "-----".len()))
        .unwrap_or(rest.len());
    out.push_str("[redacted:pem-block]");
    out.push_str(&mask_pem_blocks(&rest[end..]));
    out
}

fn mask_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut token = String::new();
    for ch in text.chars() {
        // A token is a maximal run of non-whitespace, non-quote characters;
        // secret shapes never contain whitespace.
        if ch.is_whitespace() || matches!(ch, '"' | '\'' | '`' | ',' | ';' | ')' | '(') {
            out.push_str(&mask_one_token(&token));
            token.clear();
            out.push(ch);
        } else {
            token.push(ch);
        }
    }
    out.push_str(&mask_one_token(&token));
    out
}

fn mask_one_token(token: &str) -> String {
    if token.is_empty() {
        return String::new();
    }
    for prefix in KEY_PREFIXES {
        if let Some(body) = token.strip_prefix(prefix) {
            // Enough body, and the body is base64url-ish (keys are, ordinary
            // words are not that long after the prefix).
            if body.len() >= MIN_KEY_BODY
                && body.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            {
                let kind = if prefix == "xai-" {
                    "xai-key"
                } else if prefix == "sk-ant-" {
                    "anthropic-key"
                } else {
                    "openai-key"
                };
                return format!("[redacted:{kind}]");
            }
        }
    }
    if is_jwt(token) {
        return "[redacted:jwt]".to_string();
    }
    token.to_string()
}

/// A JWS compact serialization: three base64url segments separated by dots,
/// the first two beginning `eyJ` (the base64url of `{"`).
fn is_jwt(token: &str) -> bool {
    let segments: Vec<&str> = token.split('.').collect();
    if segments.len() != 3 {
        return false;
    }
    let base64url = |s: &str| {
        !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    };
    segments[0].starts_with("eyJ")
        && segments[1].starts_with("eyJ")
        && segments.iter().all(|s| base64url(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Invented fixtures in the documented shapes; none is a real credential.
    const ANTHROPIC: &str = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-AbCdEf";
    const OPENAI: &str = "sk-abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRST1234";
    const XAI: &str = "xai-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
    const JWT: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NSJ9.c2lnbmF0dXJlX2hlcmU";

    #[test]
    fn credential_shapes_are_masked_and_ordinary_words_are_not() {
        for secret in [ANTHROPIC, OPENAI, XAI, JWT] {
            let text = format!("before {secret} after");
            let masked = mask(&text);
            assert!(!masked.contains(secret), "{secret} survived: {masked}");
            assert!(masked.starts_with("before ") && masked.ends_with(" after"));
            assert!(masked.contains("[redacted:"), "{masked}");
        }
        // Ordinary hyphenated words are not secrets.
        for ordinary in ["sk-learn", "xai-grok", "disk-usage", "taxi-fare"] {
            assert_eq!(mask(ordinary), ordinary);
        }
    }

    #[test]
    fn a_pem_block_is_masked_whole() {
        let pem =
            "-----BEGIN PRIVATE KEY-----\nMIIBVgIBADANBg\nkqhkiG9w0=\n-----END PRIVATE KEY-----";
        let masked = mask(&format!("key:\n{pem}\n."));
        assert!(!masked.contains("MIIBVgIBAD"), "{masked}");
        assert!(masked.contains("[redacted:pem-block]"), "{masked}");
    }

    #[test]
    fn contains_secret_tracks_mask() {
        assert!(contains_secret(&format!("x {ANTHROPIC} y")));
        assert!(!contains_secret("nothing to see here"));
    }
}
