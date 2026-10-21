// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Redaction of what the Tier-2 setup agent's model sees
//! (`specs/Email-Login-Link-Forwarding.md` § 5, "Redaction").
//!
//! The login address is a secret: whoever knows it can mail the account's
//! login mailbox. The confirmation code is bearer material. Before an
//! observation leaves the harness, [`Redactor::redact_value`] replaces each
//! secret wherever it occurs, case-insensitively — the address, its local
//! part on its own, a confirmation code, the value of a sensitive field —
//! with a fixed placeholder. [`Redactor::contains_secret`] is the outbound
//! scan of the model's own messages: a turn that names a secret is
//! discarded, because the model could only have got it from a redaction
//! failure.

use regex::{Regex, RegexBuilder};
use serde_json::Value;

/// What the login address becomes.
pub const LOGIN_ADDRESS_PLACEHOLDER: &str = "<login address>";
/// What a confirmation code becomes.
pub const CODE_PLACEHOLDER: &str = "<confirmation code>";
/// What the value of a sensitive field becomes.
pub const SENSITIVE_PLACEHOLDER: &str = "<redacted>";

/// The shortest local part redacted on its own: a shorter one would blank out
/// ordinary words, and the full address is redacted anyway.
const MIN_LOCAL_PART_CHARS: usize = 6;
/// The shortest code or sensitive value redacted (confirmation codes have at
/// least four digits).
const MIN_CODE_CHARS: usize = 4;

struct Secret {
    pattern: Regex,
    placeholder: &'static str,
}

/// A secret whose truncated start is also redacted at the end of a string
/// ([`Redactor`]): ASCII-lowercased, with its placeholder and the shortest
/// start that is replaced.
struct CutSecret {
    lower: String,
    placeholder: &'static str,
    min_chars: usize,
}

/// The length of the pieces of the login token that are redacted wherever
/// they occur ([`Redactor`]). Eight base32hex characters are 40 bits: page
/// text does not match one by chance, and a piece shorter than this that the
/// rule misses leaks at most seven characters of a 26-character token.
const TOKEN_FRAGMENT_CHARS: usize = 8;

/// The run's secrets and their placeholders (module documentation).
///
/// Three rules, applied in this order by [`Self::redact`]:
///
/// 1. **Truncated tails.** A backend caps what it reports (an outline name at
///    120 characters, a heading at 256, a text at 2 KiB), so a string can end
///    in the first part of a secret, cut where the cap fell. A string's tail
///    that is the start of the login address or of its local part (at least
///    [`MIN_LOCAL_PART_CHARS`] characters of it), or of a code or a sensitive
///    value (at least [`MIN_CODE_CHARS`]), is replaced.
/// 2. **Whole secrets** anywhere, case-insensitively.
/// 3. **Token pieces.** The login token (`login-<token>` in the local part,
///    [`crate::inbound_address`]) is what makes the address unguessable. Any
///    run of [`TOKEN_FRAGMENT_CHARS`] or more of its characters left in a
///    string — a page that breaks the address over two lines or two cells,
///    or a cut inside it that rule 1 did not see — is replaced too.
///
/// [`Self::contains_secret`] (the outbound scan) flags whole secrets and
/// token pieces.
#[derive(Default)]
pub struct Redactor {
    secrets: Vec<Secret>,
    /// The secrets whose truncated starts are redacted at the end of a string.
    cut_secrets: Vec<CutSecret>,
    /// Every [`TOKEN_FRAGMENT_CHARS`]-long window of the login token,
    /// ASCII-lowercased.
    token_windows: std::collections::HashSet<String>,
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Redactor").field("secrets", &self.secrets.len()).finish()
    }
}

/// The login token of a login address's local part: the alphanumeric run
/// after the last `login-` (`{slug}.login-<token>`), when it is long enough to
/// have pieces of [`TOKEN_FRAGMENT_CHARS`].
fn login_token(local_part: &str) -> Option<String> {
    let marker = format!("{}-", crate::inbound_address::LOGIN_PURPOSE);
    let lower = local_part.to_ascii_lowercase();
    let (_, rest) = lower.rsplit_once(&marker)?;
    let token: String = rest.chars().take_while(char::is_ascii_alphanumeric).collect();
    (token.len() >= TOKEN_FRAGMENT_CHARS).then_some(token)
}

impl Redactor {
    /// A redactor for `login_address` (and its local part and token).
    pub fn for_login_address(login_address: &str) -> Self {
        let mut redactor = Self::default();
        let address = login_address.trim();
        redactor.add(address, LOGIN_ADDRESS_PLACEHOLDER, 1);
        redactor.add_cut(address, LOGIN_ADDRESS_PLACEHOLDER, MIN_LOCAL_PART_CHARS);
        if let Some((local, _)) = address.split_once('@') {
            redactor.add(local, LOGIN_ADDRESS_PLACEHOLDER, MIN_LOCAL_PART_CHARS);
            redactor.add_cut(local, LOGIN_ADDRESS_PLACEHOLDER, MIN_LOCAL_PART_CHARS);
            if let Some(token) = login_token(local) {
                let chars: Vec<char> = token.chars().collect();
                redactor.token_windows = chars
                    .windows(TOKEN_FRAGMENT_CHARS)
                    .map(|window| window.iter().collect())
                    .collect();
            }
        }
        redactor
    }

    /// Redact `code` from now on.
    pub fn add_code(&mut self, code: &str) {
        self.add(code, CODE_PLACEHOLDER, MIN_CODE_CHARS);
        self.add_cut(code, CODE_PLACEHOLDER, MIN_CODE_CHARS);
    }

    /// Redact a sensitive field's `value` from now on.
    pub fn add_sensitive_value(&mut self, value: &str) {
        self.add(value, SENSITIVE_PLACEHOLDER, MIN_CODE_CHARS);
        self.add_cut(value, SENSITIVE_PLACEHOLDER, MIN_CODE_CHARS);
    }

    fn add(&mut self, secret: &str, placeholder: &'static str, min_chars: usize) {
        let secret = secret.trim();
        if secret.chars().count() < min_chars.max(1) {
            return;
        }
        let Ok(pattern) = RegexBuilder::new(&regex::escape(secret)).case_insensitive(true).build()
        else {
            return;
        };
        // Longer secrets first, so the address is replaced as a whole before
        // its local part is.
        self.secrets.push(Secret {
            pattern,
            placeholder,
        });
        self.secrets.sort_by_key(|s| std::cmp::Reverse(s.pattern.as_str().len()));
    }

    /// Redact the truncated starts of `secret` from now on (rule 1 of the
    /// type documentation). A secret of `min_chars` or fewer has no proper
    /// start that long.
    fn add_cut(&mut self, secret: &str, placeholder: &'static str, min_chars: usize) {
        let secret = secret.trim();
        if secret.chars().count() > min_chars {
            self.cut_secrets.push(CutSecret {
                lower: secret.to_ascii_lowercase(),
                placeholder,
                min_chars,
            });
        }
    }

    /// `text` with a tail that is the start of a cut secret replaced (rule 1
    /// of the type documentation). The longest such tail wins.
    fn redact_cut_tail(&self, text: String) -> String {
        // ASCII lowercasing keeps byte offsets.
        let lower = text.to_ascii_lowercase();
        let mut cut: Option<(usize, &'static str)> = None;
        for secret in &self.cut_secrets {
            // Every proper start of the secret of the minimum length or
            // more, longest first.
            let ends: Vec<usize> = secret
                .lower
                .char_indices()
                .map(|(i, _)| i)
                .filter(|&i| secret.lower[..i].chars().count() >= secret.min_chars)
                .collect();
            for &end in ends.iter().rev() {
                let prefix = &secret.lower[..end];
                if lower.ends_with(prefix) {
                    let start = lower.len() - prefix.len();
                    if text.is_char_boundary(start) && cut.is_none_or(|(c, _)| start < c) {
                        cut = Some((start, secret.placeholder));
                    }
                    break;
                }
            }
        }
        match cut {
            Some((start, placeholder)) => format!("{}{placeholder}", &text[..start]),
            None => text,
        }
    }

    /// The byte ranges of `text` covered by pieces of the login token (rule
    /// 3 of the type documentation), merged where they overlap or touch.
    fn token_spans(&self, text: &str) -> Vec<(usize, usize)> {
        let mut spans: Vec<(usize, usize)> = Vec::new();
        if self.token_windows.is_empty() || text.len() < TOKEN_FRAGMENT_CHARS {
            return spans;
        }
        let lower = text.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        for start in 0..=bytes.len() - TOKEN_FRAGMENT_CHARS {
            let end = start + TOKEN_FRAGMENT_CHARS;
            // The token is ASCII, so only an ASCII window (which lies on
            // character boundaries) can match.
            let Ok(window) = std::str::from_utf8(&bytes[start..end]) else {
                continue;
            };
            if !window.is_ascii() || !self.token_windows.contains(window) {
                continue;
            }
            match spans.last_mut() {
                Some(last) if start <= last.1 => last.1 = end,
                _ => spans.push((start, end)),
            }
        }
        spans
    }

    /// `text` with every secret replaced (the type documentation's rules).
    pub fn redact(&self, text: &str) -> String {
        // The cut tail first: the local-part pattern would otherwise replace
        // the local part of a cut address and leave its domain's start.
        let mut out = self.redact_cut_tail(text.to_string());
        for secret in &self.secrets {
            if secret.pattern.is_match(&out) {
                out = secret.pattern.replace_all(&out, secret.placeholder).into_owned();
            }
        }
        // Token pieces last, so a whole address is replaced as one.
        let spans = self.token_spans(&out);
        if spans.is_empty() {
            return out;
        }
        let mut redacted = String::with_capacity(out.len());
        let mut at = 0;
        for (start, end) in spans {
            redacted.push_str(&out[at..start]);
            redacted.push_str(LOGIN_ADDRESS_PLACEHOLDER);
            at = end;
        }
        redacted.push_str(&out[at..]);
        redacted
    }

    /// Replace every secret in every string of `value` (keys included).
    pub fn redact_value(&self, value: &mut Value) {
        match value {
            Value::String(text) => {
                let redacted = self.redact(text);
                if redacted != *text {
                    *text = redacted;
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.redact_value(item)),
            Value::Object(map) => {
                let entries = std::mem::take(map);
                for (key, mut item) in entries {
                    self.redact_value(&mut item);
                    map.insert(self.redact(&key), item);
                }
            }
            _ => {}
        }
    }

    /// Whether `text` contains any secret or a piece of the login token.
    pub fn contains_secret(&self, text: &str) -> bool {
        self.secrets.iter().any(|s| s.pattern.is_match(text)) || !self.token_spans(text).is_empty()
    }

    /// Whether any string of `value` (keys included) contains a secret.
    pub fn value_contains_secret(&self, value: &Value) -> bool {
        match value {
            Value::String(text) => self.contains_secret(text),
            Value::Array(items) => items.iter().any(|v| self.value_contains_secret(v)),
            Value::Object(map) => map
                .iter()
                .any(|(k, v)| self.contains_secret(k) || self.value_contains_secret(v)),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ADDRESS: &str = "alice.login-0f3a9c2e7b@mail.example.test";

    #[test]
    fn the_address_its_local_part_and_codes_are_replaced() {
        let mut redactor = Redactor::for_login_address(ADDRESS);
        redactor.add_code("482913");
        let mut value = json!({
            "name": "Send to ALICE.LOGIN-0F3A9C2E7B@MAIL.EXAMPLE.TEST",
            "rows": ["alice.login-0f3a9c2e7b at another host", "code 482913 here"],
            ADDRESS: true,
        });
        redactor.redact_value(&mut value);
        let text = value.to_string();
        assert!(!redactor.value_contains_secret(&value), "{text}");
        assert!(text.contains("Send to <login address>"), "{text}");
        assert!(text.contains("<login address> at another host"), "{text}");
        assert!(text.contains("code <confirmation code> here"), "{text}");
        assert!(redactor.contains_secret("forward to alice.login-0f3a9c2e7b@mail.example.test"));
        assert!(!redactor.contains_secret("forward to someone@else.example"));
        // Short values are not redacted on their own (they would blank out
        // ordinary words); the full address always is.
        let mut short = Redactor::for_login_address("a@x.example");
        short.add_code("12");
        assert_eq!(
            short.redact("a 12 at a@x.example"),
            "a 12 at <login address>"
        );
    }

    /// Regression (found in part T2B): the automation host caps an outline
    /// name at 120 characters before the harness sees it, so a rule row
    /// "… Send a copy to <address>" arrived as "… Send a copy to
    /// alice.login-0f3a9c" — the start of the address, token included — and
    /// the whole-address pattern did not match it.
    #[test]
    fn a_truncated_address_at_the_end_of_a_text_is_replaced() {
        let redactor = Redactor::for_login_address(ADDRESS);
        let cut = |n: usize| format!("Send a copy to {}", &ADDRESS[..n]);
        for n in [6, 12, 22, 30, ADDRESS.len() - 1] {
            assert_eq!(
                redactor.redact(&cut(n)),
                "Send a copy to <login address>",
                "{n}"
            );
        }
        assert_eq!(
            redactor.redact("Send a copy to ALICE.LOGIN-0F3A9C"),
            "Send a copy to <login address>"
        );
        // Shorter than the minimum, or not at the end: left alone (the full
        // address anywhere is replaced by the pattern).
        assert_eq!(
            redactor.redact("Send a copy to alice"),
            "Send a copy to alice"
        );
        assert_eq!(redactor.redact("alice.login rules"), "alice.login rules");
        let mut value = json!({ "name": cut(40) });
        redactor.redact_value(&mut value);
        assert_eq!(value["name"], "Send a copy to <login address>");
    }

    /// Review of part T2B: a code or a sensitive value cut by a cap is
    /// replaced like a cut address.
    #[test]
    fn a_truncated_code_or_sensitive_value_at_the_end_of_a_text_is_replaced() {
        let mut redactor = Redactor::for_login_address(ADDRESS);
        redactor.add_code("48291375");
        redactor.add_sensitive_value("Autofilled-Secret-77");
        assert_eq!(
            redactor.redact("Your verification code is 4829"),
            "Your verification code is <confirmation code>"
        );
        assert_eq!(
            redactor.redact("Password Autofilled-Sec"),
            "Password <redacted>"
        );
        // Shorter than the minimum, or not at the end: left alone.
        assert_eq!(redactor.redact("Year 482"), "Year 482");
        assert_eq!(redactor.redact("4829 items"), "4829 items");
    }

    /// Review of part T2B: the token is the address's secret, so a piece of
    /// it is replaced wherever it is — the address broken over two lines or
    /// two cells (`innerText` turns a `<br>` into a space), or cut inside
    /// the domain and followed by other text.
    #[test]
    fn pieces_of_the_login_token_are_replaced_anywhere() {
        // A minted address: `{slug}.login-<26 base32hex>@{domain}`.
        let token = crate::inbound_address::LoginToken::generate();
        let address = format!("alice.login-{}@mail.example.test", token.as_str());
        let token = token.as_str();
        let redactor = Redactor::for_login_address(&address);
        let split = format!(
            "Forwarding to alice.login-{} {}@mail.example.test is on",
            &token[..13],
            &token[13..]
        );
        let redacted = redactor.redact(&split);
        assert!(!redacted.contains(&token[..13]), "{redacted}");
        assert!(!redacted.contains(&token[13..]), "{redacted}");
        assert!(redactor.contains_secret(&split));
        let mut cells = json!({ "cells": [format!("alice.login-{}", &token[..9]), format!("{}@mail.example.test", &token[9..])] });
        redactor.redact_value(&mut cells);
        assert!(!redactor.value_contains_secret(&cells), "{cells}");
        assert!(!cells.to_string().contains(&token[9..]), "{cells}");
        // The address itself is still replaced as a whole.
        assert_eq!(
            redactor.redact(&format!("Send to {address}.")),
            "Send to <login address>."
        );
        // Mixed case, in the middle of other text.
        let upper = format!("x {} y", token[3..20].to_ascii_uppercase());
        assert_eq!(redactor.redact(&upper), "x <login address> y");
        // Ordinary text is untouched; a piece shorter than the window is the
        // documented residual.
        assert_eq!(
            redactor.redact("Messages from example.test"),
            "Messages from example.test"
        );
        assert!(!redactor.contains_secret(&token[..TOKEN_FRAGMENT_CHARS - 1]));
        assert!(redactor.contains_secret(&token[5..5 + TOKEN_FRAGMENT_CHARS]));
    }
}
