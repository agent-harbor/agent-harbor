// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The credential filter every captured event passes before normalization
//! (`specs/Cloud-Session-Event-Capture.md` § Security & Privacy):
//! credentials, browser cookies, `Authorization` headers and CDP debug URLs
//! never reach `CloudEventNormalizer`, `events.ahr` or an SSE broadcast.
//!
//! The filter is field-agnostic: it serializes the payload to JSON, scrubs
//! every string leaf (and blanks the value of every credential-named key it
//! finds), and decodes the result back. A payload variant added later is
//! therefore covered without touching this module.
//!
//! Two layers:
//!
//! * the shape detectors shared with every other Agent Harbor redaction
//!   (`ah_rest_api_contract::redaction::redact_secret_tokens`: provider API
//!   keys, JWTs, PEM blocks, GitHub/AWS/Slack/Stripe keys, Agent Harbor
//!   tokens);
//! * capture-specific context patterns for what browser and API capture
//!   sees and the shape detectors do not: `Authorization`/`Cookie`
//!   headers with opaque values, session cookies, credential query
//!   parameters, and Chrome DevTools Protocol endpoints
//!   (<https://chromedevtools.github.io/devtools-protocol/#endpoints>),
//!   whose URL grants full control of the browser.
//!
//! The context patterns are anchored on header and key names, not on bare
//! words, so ordinary assistant text and code (`let token = next();`) keep
//! their content.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::events::{CapturedCloudEvent, CapturedPayload};

/// What replaces a scrubbed value.
pub const REDACTED: &str = "[REDACTED]";

/// What replaces a CDP endpoint URL.
pub const CDP_URL_REDACTED: &str = "[CDP_URL_REDACTED]";

/// JSON keys whose value is a credential wherever they appear (compared
/// case-insensitively, with `-` and `_` treated alike).
const CREDENTIAL_KEYS: &[&str] = &[
    "authorization",
    "proxy_authorization",
    "cookie",
    "cookies",
    "set_cookie",
    "x_api_key",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "id_token",
    "session_token",
    "sessionkey",
    "password",
    "passwd",
    "client_secret",
    "private_key",
    "websocketdebuggerurl",
    "devtoolsfrontendurl",
];

fn is_credential_key(key: &str) -> bool {
    let normalized: String = key
        .chars()
        .map(|c| {
            if c == '-' {
                '_'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    CREDENTIAL_KEYS.contains(&normalized.as_str())
}

/// `(pattern, replacement)`, applied in order after the shape detectors.
const CONTEXT_PATTERNS: &[(&str, &str)] = &[
    // A quoted credential key in JSON text (`"authorization": "…"`), e.g. a
    // captured request echoed in tool output.
    (
        r#"(?i)"(authorization|proxy-authorization|cookie|set-cookie|x-api-key|api[_-]?key|access_token|refresh_token|id_token|session_token|sessionKey|password|client_secret|webSocketDebuggerUrl|devtoolsFrontendUrl)"\s*:\s*"(?:[^"\\]|\\.)*""#,
        r#""$1": "[REDACTED]""#,
    ),
    // Cookie headers: the whole value, to the end of the line.
    (r"(?im)\b(set-cookie|cookie)\s*:[^\r\n]*", "$1: [REDACTED]"),
    // Authorization headers with any scheme and an opaque value.
    (
        r#"(?i)\b(authorization|proxy-authorization)\s*[:=]\s*(?:(?:bearer|basic|token|digest)\s+)?[^\s"',;]+"#,
        "$1: [REDACTED]",
    ),
    // A bare bearer credential.
    (
        r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{8,}",
        "Bearer [REDACTED]",
    ),
    // Session cookies as `name=value` pairs.
    (
        r#"(?i)\b(__Secure-[A-Za-z0-9._-]+|__Host-[A-Za-z0-9._-]+|sessionKey|session_token|cf_clearance|_session|sid)=[^;\s"',&]+"#,
        "$1=[REDACTED]",
    ),
    // Credential query parameters.
    (
        r#"(?i)([?&](?:access_token|refresh_token|id_token|token|api_key|key|sig|signature|code|auth)=)[^&\s"'#]+"#,
        "$1[REDACTED]",
    ),
    // Chrome DevTools Protocol endpoints on a local address, and the
    // `devtools://` front-end.
    (
        r#"(?i)\b(?:wss?|https?)://(?:127\.0\.0\.1|localhost|\[::1\]|0\.0\.0\.0)(?::\d+)?/(?:devtools|json)\b[^\s"'<>]*"#,
        "[CDP_URL_REDACTED]",
    ),
    (r#"(?i)\bdevtools://[^\s"'<>]+"#, "[CDP_URL_REDACTED]"),
];

static CONTEXT: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    CONTEXT_PATTERNS
        .iter()
        .map(|(pattern, replacement)| {
            (
                Regex::new(pattern).expect("capture scrub patterns are valid regular expressions"),
                *replacement,
            )
        })
        .collect()
});

/// `text` with every recognized credential replaced. Borrowed when nothing
/// matched.
pub fn scrub_text(text: &str) -> Cow<'_, str> {
    let mut out = ah_rest_api_contract::redaction::redact_secret_tokens(text);
    for (regex, replacement) in CONTEXT.iter() {
        if regex.is_match(&out) {
            out = Cow::Owned(regex.replace_all(&out, *replacement).into_owned());
        }
    }
    out
}

/// Scrub a JSON document in place: credential-named keys lose their value,
/// every string leaf goes through [`scrub_text`]. Returns how many values
/// changed.
pub fn scrub_json(value: &mut Value) -> usize {
    match value {
        Value::String(text) => match scrub_text(text) {
            Cow::Borrowed(_) => 0,
            Cow::Owned(scrubbed) => {
                *text = scrubbed;
                1
            }
        },
        Value::Array(items) => items.iter_mut().map(scrub_json).sum(),
        Value::Object(map) => {
            let mut changed = 0;
            for (key, item) in map.iter_mut() {
                if is_credential_key(key) && !item.is_null() {
                    if item.as_str() != Some(REDACTED) {
                        *item = Value::String(REDACTED.to_string());
                        changed += 1;
                    }
                } else {
                    changed += scrub_json(item);
                }
            }
            changed
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
    }
}

/// A payload that cannot be scrubbed, because its scrubbed JSON no longer
/// decodes (a redaction landed where a number or enum was expected). The
/// caller drops the event rather than pass it on unscrubbed.
#[derive(Debug, thiserror::Error)]
#[error("a captured {kind} payload could not be scrubbed: {source}")]
pub struct ScrubError {
    pub kind: &'static str,
    #[source]
    pub source: serde_json::Error,
}

/// Scrub one captured event before normalization: its payload (every
/// string field of every variant, field-agnostically) and its provider
/// event id. Returns how many values changed.
pub fn scrub_event(event: &mut CapturedCloudEvent) -> Result<usize, ScrubError> {
    let kind = event.payload.kind();
    let mut json =
        serde_json::to_value(&event.payload).map_err(|source| ScrubError { kind, source })?;
    // The tag is not data; keep it out of the walk so a payload kind can
    // never be rewritten into another.
    let tag = json.as_object_mut().and_then(|map| map.remove("kind"));
    let mut changed = scrub_json(&mut json);
    if let (Some(map), Some(tag)) = (json.as_object_mut(), tag) {
        map.insert("kind".to_string(), tag);
    }
    if changed > 0 {
        event.payload = serde_json::from_value::<CapturedPayload>(json)
            .map_err(|source| ScrubError { kind, source })?;
    }
    if let Cow::Owned(id) = scrub_text(&event.provider_event_id) {
        event.provider_event_id = id;
        changed += 1;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_cookies_and_cdp_urls_are_removed() {
        let text = "GET /api\nAuthorization: Bearer abc.def-ghi_jkl\nCookie: sessionKey=s3cr3t; theme=dark\n\
                    ws://127.0.0.1:9222/devtools/browser/0b1c and devtools://devtools/bundled/inspector.html \
                    https://api.example.test/v1/x?access_token=tok123&page=2 __Secure-next-auth.session-token=zzz";
        let out = scrub_text(text);
        for secret in [
            "abc.def-ghi_jkl",
            "s3cr3t",
            "9222/devtools",
            "devtools://",
            "tok123",
            "zzz",
        ] {
            assert!(!out.contains(secret), "{secret} survived: {out}");
        }
        assert!(out.contains("page=2"), "{out}");
    }

    #[test]
    fn ordinary_code_and_prose_survive() {
        for text in [
            "let token = next_token();",
            "The author: Ada",
            "fn authorize(user: &User) -> bool",
            "see https://docs.rs/tokio/latest/tokio/",
        ] {
            assert_eq!(scrub_text(text), text);
        }
    }

    #[test]
    fn credential_keys_in_json_are_blanked() {
        let mut value = serde_json::json!({
            "headers": {"Authorization": "opaque", "Set-Cookie": ["a=b"], "accept": "json"},
            "nested": [{"access_token": "t", "n": 3}],
        });
        assert_eq!(scrub_json(&mut value), 3);
        assert_eq!(value["headers"]["Authorization"], REDACTED);
        assert_eq!(value["headers"]["Set-Cookie"], REDACTED);
        assert_eq!(value["headers"]["accept"], "json");
        assert_eq!(value["nested"][0]["access_token"], REDACTED);
        assert_eq!(value["nested"][0]["n"], 3);
    }
}
