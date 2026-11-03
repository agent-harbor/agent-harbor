// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Redaction of captured LLM traffic before it is written to a long-lived
//! record.
//!
//! `specs/Halt-Discovery.md` § "LLM traffic capture in AHR" keeps every request
//! and response a session exchanged through the LLM proxy in its AHR file, and
//! requires that *"Authorization headers, API keys and credential material are
//! redacted before writing, as `LLM-Request-Capture.md` requires for long-lived
//! records"*. This module is that redaction step. The proxy applies it to each
//! exchange before the exchange leaves the proxy process, and the recorder
//! applies it again before writing, as defence in depth.
//!
//! Four detectors run, in this order:
//!
//! 1. **Known credential values.** The values of credential-bearing headers the
//!    exchange carried (the agent's `Authorization: Bearer …`, `x-api-key`, …)
//!    are redacted wherever they occur, in the body as well as the headers. A
//!    known value is exact, so it is caught even when it has too little entropy
//!    for the heuristics (a scenario key such as `test-key-main_agent`).
//! 2. **Authorization schemes in text**: `Bearer <token>` and `Basic <token>`.
//! 3. **The secret-shielding detectors** ([`find_assigned_secret_spans`]): the
//!    credential-format signatures (OpenAI, Anthropic, AWS, GitHub, Google,
//!    Slack, Stripe keys, PEM private-key blocks), the entropy heuristic for
//!    opaque tokens, and `password = …`-style assignments. These are the
//!    detectors Outbound Secret Shielding uses
//!    (`specs/LLM-Request-Capture.md` § "Outbound Secret Shielding": *"the
//!    shielding detector is shared with the payload-redaction step"*).
//! 4. **Header names.** A header whose name says it carries credential material
//!    ([`is_sensitive_header_name`]) has its whole value replaced.
//!
//! One exception narrows the entropy heuristic alone: a token shaped like a
//! provider's object id (`resp_…`, `msg_…`, `call_…`, `toolu_…`;
//! [`is_provider_object_id`]) is kept, because those ids are how a reader
//! follows a conversation through its exchanges. A credential signature, a
//! known credential value or an assignment still redacts such a token.
//!
//! Every redaction is replaced by a marker, `[REDACTED:<detector>]`, so a reader
//! can see that something was removed and which detector removed it. The marker
//! never carries any part of the value, not even a hash: a hash of a
//! low-entropy secret such as a password is a dictionary-attack oracle.
//!
//! Detection is defence in depth, not a guarantee (see
//! [`crate::secret_patterns`]): an undeclared secret that matches no signature,
//! is too short for the entropy heuristic and is not assigned to a
//! secret-naming key can survive. That is why the capture is opt-in and refused
//! for third-party grants.

use std::sync::OnceLock;

use regex::Regex;

use crate::secret_patterns::{HIGH_ENTROPY_DETECTOR, find_assigned_secret_spans};

/// The prefix of every redaction marker.
pub const REDACTION_MARKER_PREFIX: &str = "[REDACTED";

/// Detector name for a known credential value.
pub const KNOWN_CREDENTIAL_DETECTOR: &str = "known-credential";

/// Detector name for an HTTP authorization-scheme token (`Bearer …`).
pub const AUTHORIZATION_SCHEME_DETECTOR: &str = "authorization";

/// Detector name for a credential-bearing header's whole value.
pub const SENSITIVE_HEADER_DETECTOR: &str = "credential-header";

/// Known values shorter than this are not redacted by value: a two-letter
/// "key" would otherwise erase every occurrence of those letters. Such a
/// value is still removed from its own header by the header-name rule.
pub const MIN_KNOWN_VALUE_LEN: usize = 8;

/// The marker that replaces one redacted value.
pub fn redaction_marker(detector: &str) -> String {
    format!("{REDACTION_MARKER_PREFIX}:{detector}]")
}

/// Whether a header name says its value is credential material.
///
/// Matched by substring on the lowercased name, so vendor variants
/// (`x-goog-api-key`, `anthropic-api-key`, `chatgpt-account-id`,
/// `x-amz-security-token`) are covered without being listed. The list errs
/// toward redacting: a header the investigator needed and could not read is a
/// smaller loss than a credential written to disk.
pub fn is_sensitive_header_name(name: &str) -> bool {
    const FRAGMENTS: &[&str] = &[
        "authorization",
        "auth",
        "cookie",
        "api-key",
        "apikey",
        "api_key",
        "key",
        "token",
        "secret",
        "password",
        "credential",
        "session",
        "account",
        "signature",
    ];
    let lower = name.to_ascii_lowercase();
    FRAGMENTS.iter().any(|fragment| lower.contains(fragment))
}

/// The credential values a header carries: the whole value, and for an
/// authorization scheme (`Bearer xyz`) the token after the scheme too, since
/// a body that echoes the key echoes the token, not the header line.
pub fn credential_values_from_header(name: &str, value: &str) -> Vec<String> {
    if !is_sensitive_header_name(name) {
        return Vec::new();
    }
    let value = value.trim();
    let mut values = vec![value.to_string()];
    if let Some((scheme, token)) = value.split_once(char::is_whitespace) {
        if scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("basic") {
            values.push(token.trim().to_string());
        }
    }
    values.retain(|value| value.len() >= MIN_KNOWN_VALUE_LEN);
    values
}

/// The prefixes of the object ids LLM providers mint for the exchange
/// itself: OpenAI Responses (`resp_`, and the output items `msg_`, `rs_`,
/// `fc_`, `ctc_`, `ws_`, `ig_` and their `call_` ids), Chat Completions
/// (`chatcmpl-`, `call_`), Anthropic Messages (`msg_`, `toolu_`, `srvtoolu_`,
/// `req_`) and conversations (`conv_`). See
/// <https://platform.openai.com/docs/api-reference/responses/object> and
/// <https://docs.anthropic.com/en/api/messages>.
///
/// No credential format starts with one of these. Prefixes that do name
/// credentials (`sess-`, an OpenAI session key; `sk-`, `rk_`, `pk_`, …) are
/// deliberately absent.
const PROVIDER_OBJECT_ID_PREFIXES: &[&str] = &[
    "resp", "msg", "rs", "fc", "ctc", "ws", "ig", "call", "item", "chatcmpl", "toolu", "srvtoolu",
    "req", "conv",
];

/// Whether `token` has the shape of a provider object id: one of
/// [`PROVIDER_OBJECT_ID_PREFIXES`], a `_` or `-`, then 8 to 128 letters,
/// digits and hyphens (a base62 or hex id, or a UUID).
///
/// These ids are what a reader of the captured traffic correlates by: a
/// `previous_response_id` names the response it continues, and a
/// `function_call_output` names its call by `call_id`. Masking them as
/// high-entropy tokens would turn every one into the same marker.
pub fn is_provider_object_id(token: &str) -> bool {
    PROVIDER_OBJECT_ID_PREFIXES.iter().any(|prefix| {
        token
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('_').or_else(|| rest.strip_prefix('-')))
            .is_some_and(|id| {
                (8..=128).contains(&id.len())
                    && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
    })
}

/// `Bearer <token>` / `Basic <token>` in free text. Group 1 is the token.
fn authorization_scheme_pattern() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(?:bearer|basic)\s+([A-Za-z0-9._~+/=-]{8,})").ok())
        .as_ref()
}

/// The result of redacting one text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redacted {
    /// The text with every detected value replaced by its marker.
    pub text: String,
    /// How many values were replaced.
    pub redactions: usize,
}

/// Redacts captured traffic. Holds the exact credential values known for the
/// exchange (or the session) being redacted.
#[derive(Debug, Clone, Default)]
pub struct TrafficRedactor {
    /// Longest first, so a value that contains another is replaced whole.
    known_values: Vec<String>,
}

impl TrafficRedactor {
    /// A redactor with no known values: only the pattern detectors run.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an exact credential value to redact wherever it occurs. Values
    /// shorter than [`MIN_KNOWN_VALUE_LEN`] are ignored.
    pub fn add_known_value(&mut self, value: impl Into<String>) {
        let value = value.into();
        if value.len() < MIN_KNOWN_VALUE_LEN || self.known_values.contains(&value) {
            return;
        }
        self.known_values.push(value);
        self.known_values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    }

    /// Learn the credential values of every credential-bearing header in
    /// `headers` ([`credential_values_from_header`]).
    pub fn learn_from_headers<'a>(
        &mut self,
        headers: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) {
        for (name, value) in headers {
            for known in credential_values_from_header(name, value) {
                self.add_known_value(known);
            }
        }
    }

    /// Redact one text: known values, authorization-scheme tokens, then the
    /// secret-shielding detectors.
    pub fn redact_text(&self, text: &str) -> Redacted {
        let mut redactions = 0;
        let mut out = text.to_string();

        for known in &self.known_values {
            let count = out.matches(known.as_str()).count();
            if count > 0 {
                out = out.replace(known.as_str(), &redaction_marker(KNOWN_CREDENTIAL_DETECTOR));
                redactions += count;
            }
        }

        if let Some(re) = authorization_scheme_pattern() {
            let mut rebuilt = String::with_capacity(out.len());
            let mut cursor = 0;
            for captures in re.captures_iter(&out) {
                let Some(token) = captures.get(1) else {
                    continue;
                };
                // A marker that a previous pass wrote is not a token.
                if token.as_str().starts_with(REDACTION_MARKER_PREFIX) {
                    continue;
                }
                rebuilt.push_str(&out[cursor..token.start()]);
                rebuilt.push_str(&redaction_marker(AUTHORIZATION_SCHEME_DETECTOR));
                cursor = token.end();
                redactions += 1;
            }
            rebuilt.push_str(&out[cursor..]);
            out = rebuilt;
        }

        let spans = find_assigned_secret_spans(&out);
        if !spans.is_empty() {
            let mut rebuilt = String::with_capacity(out.len());
            let mut cursor = 0;
            for span in &spans {
                // The assignment detector would otherwise take a marker that an
                // earlier pass wrote (`password = [REDACTED:…]`) for a value.
                if out[span.start..].starts_with(REDACTION_MARKER_PREFIX) {
                    continue;
                }
                // A provider's object id is opaque and random by design, so
                // the entropy heuristic takes it for a token; it is the
                // structure the reader correlates by. Only that heuristic
                // yields: a credential signature, a known value and an
                // assignment still redact it.
                if span.detector == HIGH_ENTROPY_DETECTOR
                    && is_provider_object_id(&out[span.start..span.end])
                {
                    continue;
                }
                rebuilt.push_str(&out[cursor..span.start]);
                rebuilt.push_str(&redaction_marker(span.detector));
                cursor = span.end;
                redactions += 1;
            }
            rebuilt.push_str(&out[cursor..]);
            out = rebuilt;
        }

        Redacted {
            text: out,
            redactions,
        }
    }

    /// Redact a captured body, reading the JSON strings in it.
    ///
    /// LLM traffic is JSON: a whole document, or one per line (SSE `data:`
    /// lines, WebSocket frames). Inside a JSON string a newline is the two
    /// characters `\n`, so a pattern anchored on a word boundary
    /// (`password = …` after a line break) or spanning lines (a PEM block)
    /// does not match the raw text. Each JSON string literal is therefore
    /// redacted decoded and, only when something in it was redacted,
    /// re-encoded in place: everything else keeps its exact bytes (key order,
    /// whitespace, escapes), so the stored body is the body that was sent.
    /// Scanning literals rather than parsing documents also works on a chunk
    /// of a body, which is what the recorder's second pass sees. A final pass
    /// over the whole text catches anything outside string literals.
    pub fn redact_body(&self, text: &str) -> Redacted {
        let mut redactions = 0;
        let structured = self.redact_string_literals(text, &mut redactions);
        // A chunk can begin inside a literal, which puts every quote after
        // it out of step. A second pass as if the text opened inside one
        // covers that alignment; on text that was aligned, it sees only the
        // structure between strings, and redaction is idempotent.
        let shifted = self.redact_string_literals(&format!("\"{structured}"), &mut redactions);
        let structured = shifted.strip_prefix('"').unwrap_or(&shifted);
        let last = self.redact_text(structured);
        Redacted {
            text: last.text,
            redactions: redactions + last.redactions,
        }
    }

    /// Redact the decoded content of every JSON string literal in `text`.
    /// A literal is a `"` up to the next unescaped `"` on the same line (JSON
    /// strings hold no raw line break); a quote that opens no decodable
    /// literal is left to the final raw-text pass.
    fn redact_string_literals(&self, text: &str, redactions: &mut usize) -> String {
        let bytes = text.as_bytes();
        let mut out = String::with_capacity(text.len());
        let mut copied = 0;
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] != b'"' {
                index += 1;
                continue;
            }
            let mut end = index + 1;
            let mut closed = false;
            while end < bytes.len() {
                match bytes[end] {
                    b'\\' => end += 2,
                    b'"' => {
                        closed = true;
                        break;
                    }
                    b'\n' => break,
                    _ => end += 1,
                }
            }
            if !closed {
                index += 1;
                continue;
            }
            // Both ends are ASCII quotes, so the slice is on char boundaries.
            let literal = &text[index..=end];
            if let Ok(decoded) = serde_json::from_str::<String>(literal) {
                let redacted = self.redact_text(&decoded);
                if redacted.redactions > 0 {
                    if let Ok(encoded) = serde_json::to_string(&redacted.text) {
                        out.push_str(&text[copied..index]);
                        out.push_str(&encoded);
                        copied = end + 1;
                        *redactions += redacted.redactions;
                    }
                }
            }
            index = end + 1;
        }
        out.push_str(&text[copied..]);
        out
    }

    /// Redact one header: a credential-bearing name loses its whole value,
    /// any other value goes through [`Self::redact_text`].
    pub fn redact_header(&self, name: &str, value: &str) -> Redacted {
        if is_sensitive_header_name(name) {
            return Redacted {
                text: redaction_marker(SENSITIVE_HEADER_DETECTOR),
                redactions: 1,
            };
        }
        self.redact_text(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPENAI_KEY: &str = "sk-proj-Q7b2Xk9Lm3Np8Rt4Vw6Yz1Ac5De0Fg";
    const ANTHROPIC_KEY: &str = "sk-ant-api03-Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As";

    /// Every credential class the capture must not write is absent from the
    /// redacted text, and each left a marker naming its detector.
    #[test]
    fn every_credential_class_is_removed() {
        let pem =
            "-----BEGIN RSA PRIVATE KEY-----\\nMIIEowIBAAKCAQEAx\\n-----END RSA PRIVATE KEY-----";
        let text = format!(
            r#"{{"input":"keys: {OPENAI_KEY} {ANTHROPIC_KEY} AKIAIOSFODNN7EXAMPLE ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8 {pem} password=hunter2xyz","note":"Authorization: Bearer abc.def-ghi_jkl"}}"#
        );
        let redacted = TrafficRedactor::new().redact_text(&text);
        for secret in [
            OPENAI_KEY,
            ANTHROPIC_KEY,
            "AKIAIOSFODNN7EXAMPLE",
            "ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8",
            "MIIEowIBAAKCAQEAx",
            "hunter2xyz",
            "abc.def-ghi_jkl",
        ] {
            assert!(
                !redacted.text.contains(secret),
                "{secret} survived: {}",
                redacted.text
            );
        }
        assert!(redacted.redactions >= 7, "{redacted:?}");
        // Still valid JSON: markers never introduce quotes.
        serde_json::from_str::<serde_json::Value>(&redacted.text).expect("still JSON");
        assert!(
            redacted.text.contains("[REDACTED:authorization]"),
            "{}",
            redacted.text
        );
        assert!(
            redacted.text.contains("[REDACTED:pem-private-key]"),
            "{}",
            redacted.text
        );
    }

    /// A low-entropy key no pattern recognises is still removed once it is
    /// known from the exchange's own `Authorization` header — and only then,
    /// which is what makes the known-value pass necessary.
    #[test]
    fn a_known_header_value_is_removed_from_the_body() {
        let body = r#"{"echo":"my key is test-key-main_agent"}"#;
        assert!(
            TrafficRedactor::new().redact_text(body).text.contains("test-key-main_agent"),
            "control: the patterns alone do not catch this value"
        );
        let mut redactor = TrafficRedactor::new();
        redactor.learn_from_headers([("Authorization", "Bearer test-key-main_agent")]);
        let redacted = redactor.redact_text(body);
        assert!(
            !redacted.text.contains("test-key-main_agent"),
            "{}",
            redacted.text
        );
        assert!(redacted.text.contains("[REDACTED:known-credential]"));
    }

    #[test]
    fn credential_headers_lose_their_whole_value() {
        let redactor = TrafficRedactor::new();
        for name in [
            "Authorization",
            "proxy-authorization",
            "x-api-key",
            "x-goog-api-key",
            "Cookie",
            "chatgpt-account-id",
        ] {
            let redacted = redactor.redact_header(name, "opaque");
            assert_eq!(redacted.text, "[REDACTED:credential-header]", "{name}");
        }
        let kept = redactor.redact_header("content-type", "application/json");
        assert_eq!(kept.text, "application/json");
        assert_eq!(kept.redactions, 0);
    }

    /// Ordinary LLM traffic is not mangled: prose, JSON structure and short
    /// ids survive unchanged.
    #[test]
    fn ordinary_traffic_is_unchanged() {
        let text =
            r#"data: {"type":"response.output_text.delta","delta":"pong","item_id":"msg_1"}"#;
        let redacted = TrafficRedactor::new().redact_text(text);
        assert_eq!(redacted.text, text);
        assert_eq!(redacted.redactions, 0);
    }

    /// Redacting twice changes nothing more: the recorder's second pass over
    /// the proxy's output is idempotent.
    #[test]
    fn redaction_is_idempotent() {
        let mut redactor = TrafficRedactor::new();
        redactor.learn_from_headers([("authorization", "Bearer test-key-main_agent")]);
        let once = redactor.redact_text(&format!(
            "Bearer test-key-main_agent {OPENAI_KEY} password=hunter2xyz"
        ));
        let twice = redactor.redact_text(&once.text);
        assert_eq!(twice.text, once.text);
        assert_eq!(twice.redactions, 0);
    }

    /// Found by the end-to-end capture test: inside a JSON string a line break
    /// is the two characters `\n`, so `\npassword = …` has no word boundary
    /// before `password` and a PEM block is one escaped line. Redacting the
    /// decoded strings catches both; the raw-text pass alone does not.
    #[test]
    fn json_escaped_line_breaks_do_not_hide_secrets() {
        let instructions = "notes\n\npassword = hdSentinelPass42\n\n-----BEGIN RSA PRIVATE KEY-----\nMIIEhdSentinelPemBodyQ7b2Xk9\n-----END RSA PRIVATE KEY-----\n";
        let body = serde_json::json!({"input": [{"text": instructions}]}).to_string();
        let raw = TrafficRedactor::new().redact_text(&body);
        assert!(
            raw.text.contains("hdSentinelPass42"),
            "control: the raw pass misses it"
        );

        let redactor = TrafficRedactor::new();
        for text in [
            body.clone(),
            format!("event: response.created\ndata: {body}\n\n"),
            format!("{body}\n{body}\n"),
        ] {
            let redacted = redactor.redact_body(&text);
            for secret in ["hdSentinelPass42", "MIIEhdSentinelPemBodyQ7b2Xk9"] {
                assert!(
                    !redacted.text.contains(secret),
                    "{secret} in {}",
                    redacted.text
                );
            }
            assert!(
                redacted.text.contains("[REDACTED:pem-private-key]"),
                "{}",
                redacted.text
            );
        }
        // A whole document stays the same JSON, values aside.
        let value: serde_json::Value =
            serde_json::from_str(&redactor.redact_body(&body).text).expect("JSON");
        assert!(value["input"][0]["text"].as_str().expect("text").starts_with("notes\n"));
        // Ordinary SSE is unchanged.
        let sse = "event: x\ndata: {\"type\":\"response.completed\"}\n\n";
        assert_eq!(redactor.redact_body(sse).text, sse);
    }

    /// Provider object ids survive the entropy heuristic, so a reader can
    /// follow `previous_response_id` and match a `function_call_output` to its
    /// call. The control: the same random part with no id prefix, or with a
    /// credential prefix (`sess-`, an OpenAI session key), is still masked, and
    /// a known credential value or a signature inside an id-shaped token is
    /// still removed.
    #[test]
    fn provider_object_ids_survive_and_credentials_do_not() {
        let ids = [
            "resp_68f1c2a9b7e04d3f9a1c2b3d4e5f60718293a4b5c6d7e8f9",
            "msg_01XFDUDYJgAACzvnptvVoYEL7q",
            "call_Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3",
            "toolu_01Hk8Zq3XmT7vR2pLw9YbN4cQ",
            "msg_550e8400-e29b-41d4-a716-446655440000",
            "chatcmpl-B9MHDbslfSL7Kq3cQ8ZrTpY1",
        ];
        let redactor = TrafficRedactor::new();
        for id in ids {
            assert!(is_provider_object_id(id), "{id}");
            // Control: the heuristic takes these ids for secrets (a UUID-based
            // id, hex, mostly stays under its entropy floor; it is kept either
            // way).
            assert!(
                id.contains("-e29b-") || crate::secret_patterns::is_high_entropy_secret(id),
                "control: {id} is the kind of token the heuristic masks"
            );
            let text = format!(r#"{{"previous_response_id":"{id}","call_id":"{id}"}}"#);
            assert_eq!(redactor.redact_body(&text).text, text, "{id}");
        }
        // Still masked: no id prefix, or a credential's prefix.
        for token in [
            "Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As",
            "sess-Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As",
            "msgZk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As",
        ] {
            assert!(!is_provider_object_id(token), "{token}");
            let redacted = redactor.redact_text(&format!("value {token} end"));
            assert!(!redacted.text.contains(token), "{token}: {}", redacted.text);
        }
        // A known credential with an id's shape is still removed.
        let mut known = TrafficRedactor::new();
        known.learn_from_headers([("x-api-key", "call_Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3")]);
        assert!(
            !known
                .redact_text("echo call_Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3")
                .text
                .contains("Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3")
        );
        // A signature is still matched where it occurs in id-like text.
        let text = format!("msg_ref {ANTHROPIC_KEY}");
        assert!(!redactor.redact_text(&text).text.contains(ANTHROPIC_KEY));
    }

    /// The body is stored as it was sent: only the redacted literals change,
    /// key order, spacing and escapes stay byte for byte. A chunk of a body
    /// (the recorder's view) is redacted literal by literal too.
    #[test]
    fn redaction_keeps_the_body_bytes_it_does_not_redact() {
        let body =
            "{\"z\": 1, \"input\":\"caf\\u00e9\\npassword = hdSentinelPass42\",  \"a\":[true]}";
        let redacted = TrafficRedactor::new().redact_body(body);
        assert_eq!(
            redacted.text,
            "{\"z\": 1, \"input\":\"café\\npassword = [REDACTED:assigned-secret]\",  \"a\":[true]}"
        );
        let untouched = "{\"z\": 1,  \"b\":\"caf\\u00e9\", \"a\":[true]}";
        assert_eq!(
            TrafficRedactor::new().redact_body(untouched).text,
            untouched
        );
        // A fragment: the first literal is cut, the second is whole.
        let fragment = "ing\", \"text\":\"x\\npassword = hdSentinelPass42\"}, {\"te";
        let redacted = TrafficRedactor::new().redact_body(fragment);
        assert!(
            !redacted.text.contains("hdSentinelPass42"),
            "{}",
            redacted.text
        );
    }

    #[test]
    fn short_known_values_are_ignored() {
        let mut redactor = TrafficRedactor::new();
        redactor.add_known_value("ab");
        assert_eq!(redactor.redact_text("abc").text, "abc");
    }
}
