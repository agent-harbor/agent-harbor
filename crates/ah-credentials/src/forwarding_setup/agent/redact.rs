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

/// The run's secrets and their placeholders (module documentation).
#[derive(Default)]
pub struct Redactor {
    secrets: Vec<Secret>,
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Redactor").field("secrets", &self.secrets.len()).finish()
    }
}

impl Redactor {
    /// A redactor for `login_address` (and its local part).
    pub fn for_login_address(login_address: &str) -> Self {
        let mut redactor = Self::default();
        redactor.add(login_address, LOGIN_ADDRESS_PLACEHOLDER, 1);
        if let Some((local, _)) = login_address.split_once('@') {
            redactor.add(local, LOGIN_ADDRESS_PLACEHOLDER, MIN_LOCAL_PART_CHARS);
        }
        redactor
    }

    /// Redact `code` from now on.
    pub fn add_code(&mut self, code: &str) {
        self.add(code, CODE_PLACEHOLDER, MIN_CODE_CHARS);
    }

    /// Redact a sensitive field's `value` from now on.
    pub fn add_sensitive_value(&mut self, value: &str) {
        self.add(value, SENSITIVE_PLACEHOLDER, MIN_CODE_CHARS);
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

    /// `text` with every secret replaced.
    pub fn redact(&self, text: &str) -> String {
        let mut out = text.to_string();
        for secret in &self.secrets {
            if secret.pattern.is_match(&out) {
                out = secret.pattern.replace_all(&out, secret.placeholder).into_owned();
            }
        }
        out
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

    /// Whether `text` contains any secret.
    pub fn contains_secret(&self, text: &str) -> bool {
        self.secrets.iter().any(|s| s.pattern.is_match(text))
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
}
