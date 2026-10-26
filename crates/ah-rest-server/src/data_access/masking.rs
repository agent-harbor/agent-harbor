// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-side masking of secrets in content responses
//! (`specs/Sensitive-Data-Sources.md` § "Masking").
//!
//! Before content leaves the daemon, every secret the detectors find is
//! replaced with a typed placeholder: `[masked: github-token …Q7r8]`. The
//! detectors are those of Outbound Secret Shielding plus the values of
//! `password = …`-style assignments
//! (`ah_credentials::secret_patterns::find_assigned_secret_spans`). Masking is
//! applied for every principal and every surface, so the WebUI, the Electron
//! GUI and the CLI all show the masked form; it is defence in depth behind
//! authentication and budgets, since no detector finds every secret.
//!
//! The placeholder keeps the last four characters only of a long opaque
//! credential, enough for a user to recognise which key it was. A password or a
//! private key keeps none: four characters of a seven-character password are
//! most of it.

use ah_credentials::secret_patterns::{
    ASSIGNED_SECRET_DETECTOR, HIGH_ENTROPY_DETECTOR, find_assigned_secret_spans,
};

/// Shortest secret whose last four characters the placeholder shows.
const MIN_LEN_FOR_SUFFIX: usize = 16;

/// The text with every detected secret masked, and how many were masked.
/// Text without secrets is returned unchanged (and counts zero).
pub fn mask_text(text: &str) -> (String, usize) {
    let spans = find_assigned_secret_spans(text);
    if spans.is_empty() {
        return (text.to_string(), 0);
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for span in &spans {
        out.push_str(&text[last..span.start]);
        out.push_str(&placeholder(span.detector, &text[span.start..span.end]));
        last = span.end;
    }
    out.push_str(&text[last..]);
    (out, spans.len())
}

/// Mask `text` in place, adding the number masked to `count`.
pub fn mask_in_place(text: &mut String, count: &mut usize) {
    let (masked, found) = mask_text(text);
    if found > 0 {
        *text = masked;
        *count += found;
    }
}

/// Mask an optional field in place.
pub fn mask_option_in_place(text: &mut Option<String>, count: &mut usize) {
    if let Some(text) = text.as_mut() {
        mask_in_place(text, count);
    }
}

/// Mask every string in a JSON document in place (object keys are left as
/// they are), adding the number masked to `count`.
pub fn mask_json_strings(value: &mut serde_json::Value, count: &mut usize) {
    match value {
        serde_json::Value::String(text) => mask_in_place(text, count),
        serde_json::Value::Array(items) => {
            for item in items {
                mask_json_strings(item, count);
            }
        }
        serde_json::Value::Object(map) => {
            for item in map.values_mut() {
                mask_json_strings(item, count);
            }
        }
        _ => {}
    }
}

/// The placeholder for one secret found by `detector`.
fn placeholder(detector: &str, value: &str) -> String {
    let kind = match detector {
        HIGH_ENTROPY_DETECTOR => "token",
        ASSIGNED_SECRET_DETECTOR => "secret",
        "pem-private-key" => "private-key",
        other => other,
    };
    let shows_suffix = !matches!(detector, ASSIGNED_SECRET_DETECTOR | "pem-private-key")
        && value.chars().count() >= MIN_LEN_FOR_SUFFIX;
    if shows_suffix {
        let suffix: String = {
            let chars: Vec<char> = value.chars().collect();
            chars[chars.len() - 4..].iter().collect()
        };
        format!("[masked: {kind} …{suffix}]")
    } else {
        format!("[masked: {kind}]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn known_formats_keep_a_short_suffix_and_passwords_none() {
        let text = "key ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8 and password: hunter22 ok";
        let (masked, count) = mask_text(text);
        assert_eq!(count, 2);
        assert_eq!(
            masked,
            "key [masked: github-token …Q7r8] and password: [masked: secret] ok"
        );
        assert!(!masked.contains("hunter22"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn private_keys_and_opaque_tokens_are_masked() {
        let pem = "-----BEGIN PRIVATE KEY-----\nMIIBVQIBADANBg\n-----END PRIVATE KEY-----";
        let (masked, count) = mask_text(&format!("here: {pem} done"));
        assert_eq!(count, 1);
        assert_eq!(masked, "here: [masked: private-key] done");
        let (masked, count) = mask_text("bearer Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As");
        assert_eq!(count, 1);
        assert_eq!(masked, "bearer [masked: token …j0As]");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn text_without_secrets_is_unchanged_and_masking_is_idempotent() {
        let prose = "Refactor the parser so that errors name the line, please.";
        assert_eq!(mask_text(prose), (prose.to_string(), 0));
        let (once, _) = mask_text("token=sk-proj-AAAABBBBCCCCDDDDEEEEFFFF1234");
        assert_eq!(mask_text(&once), (once.clone(), 0));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn json_documents_are_masked_in_every_string() {
        let mut document = serde_json::json!({
            "title": "keys",
            "turns": [{"role": "user", "content": "AKIAIOSFODNN7EXAMPLE"}],
            "count": 3
        });
        let mut count = 0;
        mask_json_strings(&mut document, &mut count);
        assert_eq!(count, 1);
        assert_eq!(
            document["turns"][0]["content"],
            "[masked: aws-access-key …MPLE]"
        );
        assert_eq!(document["turns"][0]["role"], "user");
        assert_eq!(document["count"], 3);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn in_place_helpers_count() {
        let mut count = 0;
        let mut text = "AKIAIOSFODNN7EXAMPLE".to_string();
        mask_in_place(&mut text, &mut count);
        let mut none: Option<String> = None;
        mask_option_in_place(&mut none, &mut count);
        let mut some = Some("pwd=correcthorse".to_string());
        mask_option_in_place(&mut some, &mut count);
        assert_eq!(count, 2);
        assert_eq!(text, "[masked: aws-access-key …MPLE]");
        assert_eq!(some.as_deref(), Some("pwd=[masked: secret]"));
    }
}
