// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Content-redaction filter for the read-only session viewer
//! (Session-Sharing **M4**, `Session-Sharing.md` §"Read-Only Viewer").
//!
//! A shared session is a projection of the owner's event stream. What a grantee
//! (viewer) may see is **content-filtered by policy**: secrets, credential
//! values, and (optionally) tool-output/path fragments are scrubbed from the
//! shared view *without affecting the owner's own view*. This module is the
//! load-bearing security piece — it is applied at the server layer so redaction
//! is enforced regardless of client (the owner path never calls it).
//!
//! The pattern table consolidates the same best-effort secret shapes used by the
//! platform's existing scrubbers (`ah_hang_diag::evidence::redact_string` and the
//! Delegated-Agent output-filter), so a viewer stream is scrubbed with the same
//! detectors the rest of the platform trusts. Detection is **best-effort** and
//! **irreversible**: patterns may miss novel token formats and the original value
//! cannot be recovered from a redacted stream.
//!
//! # Example
//!
//! ```
//! use ah_rest_api_contract::redaction::{redact_secrets, contains_known_secret};
//!
//! let owner_view = "deploy key AKIAIOSFODNN7EXAMPLE for prod";
//! assert!(contains_known_secret(owner_view));
//! let grantee_view = redact_secrets(owner_view);
//! assert!(!grantee_view.contains("AKIAIOSFODNN7EXAMPLE"));
//! ```

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// Generic placeholder substituted for a redacted value when a pattern does not
/// provide its own descriptive tag.
pub const REDACTED_PLACEHOLDER: &str = "[REDACTED]";

/// Placeholder substituted for a redacted file *path* value under the
/// [`ContentRedaction::file_paths`] category (Redaction milestone **S4**).
pub const FILE_PATH_REDACTED: &str = "[FILE_PATH_REDACTED]";

/// Placeholder substituted for a redacted tool *output* value under the
/// [`ContentRedaction::tool_output`] category (Redaction milestone **S4**).
pub const TOOL_OUTPUT_REDACTED: &str = "[TOOL_OUTPUT_REDACTED]";

/// Placeholder substituted for a redacted file *content*/body value under the
/// [`ContentRedaction::file_content`] category (Redaction milestone **S4**).
pub const FILE_CONTENT_REDACTED: &str = "[FILE_CONTENT_REDACTED]";

/// The content-redaction policy applied to a viewer-scoped projection of the
/// owner's data (Redaction milestone **S2**).
///
/// This is the single knob every server-side builder (SSE stream, diff,
/// snapshot, conversation, files) threads through so a viewer scope can be
/// filtered uniformly. The default is [`RedactionPolicy::None`] — the owner /
/// org-member path — which is **zero-overhead**: [`redact_value`] and
/// [`redact_text`] return immediately without traversing the value, preserving
/// the invariant that the owner's own view is never touched.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RedactionPolicy {
    /// Owner / org-members scope: no redaction, no traversal (zero-overhead).
    #[default]
    None,
    /// External default: scrub the best-effort known-secret shapes from every
    /// string leaf (today's [`redact_json_in_place`] behavior).
    SecretsOnly,
    /// Content-category redaction (Redaction milestone **S4**). Runs the
    /// [`SecretsOnly`](RedactionPolicy::SecretsOnly) pass **first** (so a
    /// content-category scope is never *less* redacted than a secrets-only
    /// scope), then a **field-aware** structural pass over the JSON that replaces
    /// the values of path-/output-/content-bearing fields with a category
    /// placeholder for each flag set in the [`ContentRedaction`]. Operator
    /// opt-in via `sharing.redact-categories` (default off).
    ContentCategory(ContentRedaction),
}

/// Content categories to scrub from an external viewer's stream (Redaction
/// milestone **S4**). Each flag, when set, drives the field-aware structural
/// pass in [`redact_value`] under [`RedactionPolicy::ContentCategory`]. Mirrors
/// `ah_config_types::sharing::RedactCategories` (the operator opt-in), decoupled
/// from the config crate so the contract stays config-agnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ContentRedaction {
    /// Scrub file *contents* (bodies) from the viewer's stream.
    pub file_content: bool,
    /// Scrub file *paths* from the viewer's stream.
    pub file_paths: bool,
    /// Scrub tool *output* from the viewer's stream.
    pub tool_output: bool,
}

impl From<ah_config_types::sharing::RedactCategories> for ContentRedaction {
    fn from(c: ah_config_types::sharing::RedactCategories) -> Self {
        ContentRedaction {
            file_content: c.file_content,
            file_paths: c.file_paths,
            tool_output: c.tool_output,
        }
    }
}

/// Derive the [`RedactionPolicy`] for a share stream from the operator's sharing
/// config and whether the audience is **external** (Redaction milestone **S4**).
///
/// - internal / owner (`external == false`) ⇒ [`RedactionPolicy::None`] (the
///   zero-traversal owner invariant; never redacted);
/// - external + no content category opted in ⇒ [`RedactionPolicy::SecretsOnly`]
///   (the always-on secret scrub — the pre-S4 default, unchanged);
/// - external + at least one `redact-categories` flag ⇒
///   [`RedactionPolicy::ContentCategory`] with those categories (a superset of
///   secrets-only).
///
/// This is the single server-side seam mapping `(config, external)` to a policy,
/// so a client can never downgrade an external share (the scope is decided from
/// the grant record, not a request param).
pub fn external_share_policy(
    cfg: &ah_config_types::sharing::SharingConfig,
    external: bool,
) -> RedactionPolicy {
    if !external {
        return RedactionPolicy::None;
    }
    if cfg.redact_categories.any() {
        RedactionPolicy::ContentCategory(cfg.redact_categories.into())
    } else {
        RedactionPolicy::SecretsOnly
    }
}

/// Secrets recognised by their own shape: a value matching one of these is a
/// credential wherever it appears, so the match never extends past the value.
/// That makes them safe on structured text such as a JSON log record, where
/// the [`CONTEXT_PATTERNS`] could run past a field into the rest of the line.
///
/// Each entry is `(regex, replacement)`. Anthropic (`sk-ant-…`), OpenAI
/// (`sk-…`), xAI (`xai-…`) keys, JWTs and PEM blocks are matched first by the
/// shared detectors in `ah_domain_types::secret_patterns` (see
/// `redact_secrets`), which the chat-history tokenizer uses too.
const TOKEN_PATTERNS: &[(&str, &str)] = &[
    // Agent Harbor's own credentials: LLM proxy device (`ahpx_`) and service
    // (`ahps_`) tokens and capability tokens (`ahct_`). A service token may
    // hold any ASCII graphic character (`ServiceToken::new`), so the token
    // runs to the next delimiter, and it is matched wherever it starts (it
    // may follow `=`, `%3D` or another word) — over-matching is accepted
    // here. Before the key/value pattern, so that pattern does not leave the
    // token's prefix behind.
    (r#"ah(?:px|ps|ct)_[^\s"'<>,;)\]}]+"#, "[AH_TOKEN_REDACTED]"),
    // GitHub personal access tokens (classic + fine-grained).
    (r"ghp_[A-Za-z0-9]{36}", "[GITHUB_TOKEN_REDACTED]"),
    (r"github_pat_[A-Za-z0-9_]{22,}", "[GITHUB_PAT_REDACTED]"),
    // AWS access key IDs.
    (r"AKIA[A-Z0-9]{16}", "[AWS_KEY_REDACTED]"),
    // Slack tokens.
    (r"xox[bpa]-[A-Za-z0-9\-]+", "[SLACK_TOKEN_REDACTED]"),
    // Stripe keys.
    (r"sk_live_[A-Za-z0-9]{24,}", "[STRIPE_KEY_REDACTED]"),
    (r"sk_test_[A-Za-z0-9]{24,}", "[STRIPE_TEST_KEY_REDACTED]"),
    // The value of any `PRAGMA [schema.]key/rekey/hexkey/hexrekey`, as it
    // carries the daemon key and the history keys (`ah_local_db::sqlcipher`)
    // wherever the statement text reaches a record (0.6.18 HF-keyredact):
    // quoted (single, double or a JSON-escaped double quote), a blob literal,
    // or up to the next delimiter, so a JSON record keeps its structure. `key`
    // must end the word: `PRAGMA key_count` is not one. Before the bare key
    // literal below, which it would otherwise leave half-replaced.
    (
        r#"(?i)(\bPRAGMA\s+(?:\w+\.)?(?:hex)?(?:re)?key\b\s*=?\s*)(?:'[^']*'|x'[^']*'|\\?"(?:[^"\\]|\\[^"])*\\?"|[^\s"',;)\]}]+)"#,
        "${1}[REDACTED]",
    ),
    // A SQLCipher raw key literal (`x'<hex>'`, 256 bits or more) anywhere
    // else, such as SQLite's `near "…"` syntax-error echo. A shorter blob
    // literal is ordinary data and passes.
    (r"(?i)x'[0-9a-f]{64,}'", "[SQLCIPHER_KEY_REDACTED]"),
];

/// Secrets recognised by what precedes them (a key, a header, a scheme). They
/// mask the rest of a free-text token, so they may over-match (false positives
/// are acceptable for a shared view) but should not miss real secrets. Applied
/// after the [`TOKEN_PATTERNS`]. Replacements may reference capture groups
/// (`$1`) to keep a non-sensitive key prefix while masking its value.
const CONTEXT_PATTERNS: &[(&str, &str)] = &[
    // General api_key=/token:/password= style key/value pairs.
    (
        r"(?i)(api[_-]?key|token|secret|password|passwd|pwd|auth|credential)\s*[=:]\s*\S+",
        "$1=[REDACTED]",
    ),
    // Bearer JWTs (header.payload.signature).
    (
        r"Bearer\s+[A-Za-z0-9\-_]+\.[A-Za-z0-9\-_]+\.[A-Za-z0-9\-_]+",
        "Bearer [JWT_REDACTED]",
    ),
    // AWS secret access keys.
    (
        r"(?i)(aws_secret_access_key\s*[=:]\s*)[A-Za-z0-9/+=]{40}",
        "$1[AWS_SECRET_REDACTED]",
    ),
    // URL-embedded credentials (https://user:pass@host).
    (r"(https?://)[^:/@\s]+:[^@/\s]+@", "$1[CREDENTIALS]@"),
    // Azure connection strings.
    (
        r"(?i)(DefaultEndpointsProtocol|AccountKey|SharedAccessSignature)\s*=\s*[^;]+",
        "$1=[AZURE_REDACTED]",
    ),
    // Hex-shaped secrets in common auth headers.
    (
        r"(?i)(x-api-key|authorization|x-auth-token)\s*[=:]\s*[A-Fa-f0-9]{32,}",
        "$1=[HEX_TOKEN_REDACTED]",
    ),
    // Basic auth base64 blobs.
    (
        r"(?i)(basic\s+)[A-Za-z0-9+/]{20,}={0,2}",
        "$1[BASIC_AUTH_REDACTED]",
    ),
];

struct CompiledPattern {
    re: Regex,
    replacement: &'static str,
}

fn compile(patterns: &'static [(&'static str, &'static str)]) -> Vec<CompiledPattern> {
    patterns
        .iter()
        .filter_map(|(pattern, replacement)| {
            Regex::new(pattern).ok().map(|re| CompiledPattern { re, replacement })
        })
        .collect()
}

static TOKENS: LazyLock<Vec<CompiledPattern>> = LazyLock::new(|| compile(TOKEN_PATTERNS));
static CONTEXT: LazyLock<Vec<CompiledPattern>> = LazyLock::new(|| compile(CONTEXT_PATTERNS));

/// Apply `patterns` in order to `text`.
fn replace_all<'a>(
    mut text: std::borrow::Cow<'a, str>,
    patterns: &[CompiledPattern],
) -> std::borrow::Cow<'a, str> {
    for pattern in patterns {
        if pattern.re.is_match(&text) {
            text = std::borrow::Cow::Owned(
                pattern.re.replace_all(&text, pattern.replacement).into_owned(),
            );
        }
    }
    text
}

/// Scrub best-effort secrets/credentials from a free-text string, returning a
/// new string with matches replaced by descriptive placeholders. Non-sensitive
/// text is returned unchanged.
pub fn redact_secrets(input: &str) -> String {
    replace_all(redact_secret_tokens(input), &CONTEXT).into_owned()
}

/// Scrub only the secrets recognised by their own shape (Agent Harbor tokens,
/// provider API keys, JWTs, PEM blocks, GitHub, AWS, Slack and Stripe keys).
/// Unlike [`redact_secrets`] it never masks text *after* a key such as
/// `token=`, so it leaves the structure of a formatted record intact — a JSON
/// log line stays valid JSON — and is what a log writer applies to every
/// record. Error text that is stored or shown as free text should go through
/// [`redact_secrets`] instead.
pub fn redact_secret_tokens(input: &str) -> std::borrow::Cow<'_, str> {
    // The shared detectors first: they match whole PEM blocks (body included)
    // and the key shapes the history tokenizer also refuses to index.
    let shared = ah_domain_types::secret_patterns::replace_secrets(input, |kind| {
        std::borrow::Cow::Borrowed(shared_placeholder(kind))
    });
    replace_all(shared, &TOKENS)
}

/// Returns `true` when `input` matches at least one known secret pattern.
/// Useful for assertions and pre-mint visibility previews.
pub fn contains_known_secret(input: &str) -> bool {
    ah_domain_types::secret_patterns::contains_secret(input)
        || TOKENS.iter().chain(CONTEXT.iter()).any(|pattern| pattern.re.is_match(input))
}

/// The placeholder for a secret found by the shared detectors.
fn shared_placeholder(kind: ah_domain_types::secret_patterns::SecretKind) -> &'static str {
    use ah_domain_types::secret_patterns::SecretKind;
    match kind {
        SecretKind::AnthropicKey => "[ANTHROPIC_KEY_REDACTED]",
        SecretKind::OpenAiKey => "[OPENAI_KEY_REDACTED]",
        SecretKind::XaiKey => "[XAI_KEY_REDACTED]",
        SecretKind::Jwt => "[JWT_REDACTED]",
        SecretKind::PemBlock => "[PEM_BLOCK_REDACTED]",
    }
}

/// Recursively redact every string value inside a JSON document in place.
///
/// This is the shared-view transform applied to a public event payload: because
/// event content can surface in many differently-named fields (log messages,
/// tool output, diffs, thoughts, ...), redacting *all* string leaves is the
/// robust, field-agnostic policy for a grantee stream. Object keys are left
/// untouched — only values are scrubbed.
pub fn redact_json_in_place(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(s) => {
            if contains_known_secret(s) {
                *s = redact_secrets(s);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items.iter_mut() {
                redact_json_in_place(item);
            }
        }
        serde_json::Value::Object(map) => {
            for (_key, v) in map.iter_mut() {
                redact_json_in_place(v);
            }
        }
        _ => {}
    }
}

/// Apply a [`RedactionPolicy`] to a JSON document in place.
///
/// This is the single consolidated entry point every viewer-scoped builder
/// calls. Its defining property is the **zero-overhead owner path**: under
/// [`RedactionPolicy::None`] it returns immediately without touching (or even
/// traversing) `value`, so the owner's own view carries no redaction cost.
///
/// - [`RedactionPolicy::None`] ⇒ no-op (no traversal).
/// - [`RedactionPolicy::SecretsOnly`] ⇒ exactly [`redact_json_in_place`].
/// - [`RedactionPolicy::ContentCategory`] ⇒ the secrets pass **first** (never
///   *less* redacted than secrets-only), then a field-aware structural pass that
///   replaces path-/output-/content-bearing field values with a category
///   placeholder for each flag set (see [`redact_categories_in_place`]).
pub fn redact_value(value: &mut serde_json::Value, policy: RedactionPolicy) {
    match policy {
        // Zero-cost owner invariant: no traversal.
        RedactionPolicy::None => {}
        RedactionPolicy::SecretsOnly => redact_json_in_place(value),
        RedactionPolicy::ContentCategory(categories) => {
            // Secrets are always scrubbed (the MUST); run that first so
            // non-matching fields still get the secret scrub, then overlay the
            // category-specific structural pass.
            redact_json_in_place(value);
            redact_categories_in_place(value, &categories);
        }
    }
}

/// Field names whose value is a file *path* (or array of paths). Matched
/// case-sensitively against the public event/diff/file JSON key set (snake_case
/// and camelCase variants of the real contract fields). See
/// [`ContentRedaction::file_paths`].
const FILE_PATH_FIELDS: &[&str] = &[
    "path",
    "file_path",
    "filePath",
    "old_path",
    "oldPath",
    "paths",
    "file",
    "files",
];

/// Field names whose value is tool *output*. Matched against the real
/// tool-result / recording field names. See [`ContentRedaction::tool_output`].
const TOOL_OUTPUT_FIELDS: &[&str] = &[
    "tool_output",
    "toolOutput",
    "output",
    "result",
    "stdout",
    "stderr",
];

/// Field names whose value is a file *content*/body (including a unified `diff`
/// hunk body). See [`ContentRedaction::file_content`].
const FILE_CONTENT_FIELDS: &[&str] = &[
    "file_content",
    "fileContent",
    "content",
    "contents",
    "body",
    "diff",
];

/// Return the category placeholder for an object key when its category is
/// enabled, or `None` when the key is not category-bearing (or its flag is off).
fn category_placeholder(key: &str, categories: &ContentRedaction) -> Option<&'static str> {
    if categories.file_paths && FILE_PATH_FIELDS.contains(&key) {
        Some(FILE_PATH_REDACTED)
    } else if categories.tool_output && TOOL_OUTPUT_FIELDS.contains(&key) {
        Some(TOOL_OUTPUT_REDACTED)
    } else if categories.file_content && FILE_CONTENT_FIELDS.contains(&key) {
        Some(FILE_CONTENT_REDACTED)
    } else {
        None
    }
}

/// Field-aware content-category structural pass (Redaction milestone **S4**).
///
/// Walks the JSON. At each object, a key matching an enabled category has its
/// **string** value (or the string elements of an **array-of-strings** value)
/// replaced with that category's placeholder. A matched key whose value is an
/// object or an array of objects is *recursed into* rather than blanket-replaced
/// — so, e.g., a diff `files: [{ "path": ..., "status": "modified" }]` array has
/// only the nested `path` scrubbed and the `status` label preserved. Keys are
/// never rewritten; only values are.
fn redact_categories_in_place(value: &mut serde_json::Value, categories: &ContentRedaction) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, v) in map.iter_mut() {
                match category_placeholder(key, categories) {
                    Some(placeholder) => replace_category_leaves(v, placeholder, categories),
                    None => redact_categories_in_place(v, categories),
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items.iter_mut() {
                redact_categories_in_place(item, categories);
            }
        }
        _ => {}
    }
}

/// Replace the string value(s) held directly under a category-matched key with
/// `placeholder`. A string leaf is replaced; an array has each string element
/// replaced and each non-string element recursed with the normal field-aware
/// walk; a nested object is recursed (not blanket-replaced) so unrelated leaves
/// (e.g. a file's `status`) survive.
fn replace_category_leaves(
    value: &mut serde_json::Value,
    placeholder: &'static str,
    categories: &ContentRedaction,
) {
    match value {
        serde_json::Value::String(s) => *s = placeholder.to_string(),
        serde_json::Value::Array(items) => {
            for item in items.iter_mut() {
                match item {
                    serde_json::Value::String(s) => *s = placeholder.to_string(),
                    other => redact_categories_in_place(other, categories),
                }
            }
        }
        // A matched key over a nested object: recurse the field-aware walk so
        // only genuinely category-bearing nested leaves are scrubbed.
        other => redact_categories_in_place(other, categories),
    }
}

/// Apply a [`RedactionPolicy`] to a free-text string.
///
/// Mirrors [`redact_value`] for the text-oriented builders (rendered
/// conversation exports, raw file bodies). Under [`RedactionPolicy::None`] the
/// input is returned borrowed and unchanged (zero-overhead owner path); a
/// redacting policy runs [`redact_secrets`].
///
/// Content **categories** are field-aware and only meaningful for
/// [`redact_value`] (which sees JSON keys); free text carries no field
/// structure, so [`RedactionPolicy::ContentCategory`] here is treated exactly
/// like [`RedactionPolicy::SecretsOnly`] — the always-on secret scrub.
pub fn redact_text(input: &str, policy: RedactionPolicy) -> std::borrow::Cow<'_, str> {
    match policy {
        // Zero-cost owner invariant: borrow the input unchanged.
        RedactionPolicy::None => std::borrow::Cow::Borrowed(input),
        // Category redaction is field-aware (redact_value only); free text falls
        // back to the always-on secret scrub.
        RedactionPolicy::SecretsOnly | RedactionPolicy::ContentCategory(_) => {
            if contains_known_secret(input) {
                std::borrow::Cow::Owned(redact_secrets(input))
            } else {
                std::borrow::Cow::Borrowed(input)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_common_secret_shapes() {
        let cases = [
            "AKIAIOSFODNN7EXAMPLE",
            "sk-abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRST1234",
            "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
            "api_key=super-secret-value-123",
            "Bearer eyJhbGciOiJI.eyJzdWIiOiIx.abcDEF123",
        ];
        for raw in cases {
            assert!(contains_known_secret(raw), "should detect: {raw}");
            let out = redact_secrets(raw);
            assert!(!out.contains("EXAMPLE") || !raw.contains("EXAMPLE"));
            assert_ne!(out, raw, "should have redacted: {raw}");
        }
    }

    /// The shape-only scrub a log writer applies replaces the token alone: it
    /// leaves `key=value` fields and the rest of a JSON line untouched, and
    /// borrows when there is nothing to scrub.
    #[test]
    fn secret_tokens_are_scrubbed_without_touching_their_context() {
        let line = r#"{"fields":{"auth":"ok","token_count":5,"error":"refused ahpx_abc0123456789"},"target":"t"}"#;
        assert_eq!(
            redact_secret_tokens(line),
            r#"{"fields":{"auth":"ok","token_count":5,"error":"refused [AH_TOKEN_REDACTED]"},"target":"t"}"#
        );
        for shaped in [
            "AKIAIOSFODNN7EXAMPLE",
            "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
            "ahps_service-0123",
            "sk-abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRST1234",
        ] {
            let out = redact_secret_tokens(shaped);
            assert_ne!(out, shaped, "a shaped secret is scrubbed: {shaped}");
        }
        let plain = "credential=work-account token_count=5 auth: ok";
        assert!(matches!(
            redact_secret_tokens(plain),
            std::borrow::Cow::Borrowed(_)
        ));
        assert_eq!(
            redact_secrets("credential=work-account"),
            "credential=[REDACTED]",
            "the free-text scrub still masks after a key"
        );
    }

    #[test]
    fn masks_sds1_shapes_completely() {
        // Invented fixtures in the documented shapes.
        let cases = [
            (
                "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWx0123",
                "[ANTHROPIC_KEY_REDACTED]",
            ),
            (
                "sk-proj-Ab3dEf6hIj9kLmN0pQrStUvWxYz_0123456789",
                "[OPENAI_KEY_REDACTED]",
            ),
            (
                "xai-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789",
                "[XAI_KEY_REDACTED]",
            ),
            (
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJmaXh0dXJlIn0.c2lnbmF0dXJlLWZpeHR1cmU",
                "[JWT_REDACTED]",
            ),
            (
                "-----BEGIN EC PRIVATE KEY-----\nMHcCAQEEIFixtureFixtureFixture\nZmFrZQ==\n-----END EC PRIVATE KEY-----",
                "[PEM_BLOCK_REDACTED]",
            ),
        ];
        for (secret, placeholder) in cases {
            let text = format!("value: {secret} end");
            assert!(contains_known_secret(&text), "{secret}");
            let out = redact_secrets(&text);
            assert_eq!(out, format!("value: {placeholder} end"));
        }
        // The PEM body never survives, not even line by line.
        let out = redact_secrets(
            "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADAN\nQUJD\n-----END PRIVATE KEY-----",
        );
        assert!(
            !out.contains("MIIEvQIBADAN") && !out.contains("QUJD"),
            "{out}"
        );
    }

    #[test]
    fn leaves_benign_text_untouched() {
        let benign = "The build passed in 12s and touched src/main.rs";
        assert!(!contains_known_secret(benign));
        assert_eq!(redact_secrets(benign), benign);
    }

    #[test]
    fn redacts_nested_json_values_only() {
        let mut value = serde_json::json!({
            "type": "log",
            "message": "using AKIAIOSFODNN7EXAMPLE to deploy",
            "nested": ["ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789", "harmless"],
        });
        redact_json_in_place(&mut value);
        let serialized = value.to_string();
        assert!(!serialized.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(!serialized.contains("ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"));
        // Object keys and benign values survive.
        assert_eq!(value["type"], serde_json::json!("log"));
        assert_eq!(value["nested"][1], serde_json::json!("harmless"));
    }

    fn planted_secret_json() -> serde_json::Value {
        serde_json::json!({
            "type": "log",
            "message": "using AKIAIOSFODNN7EXAMPLE to deploy",
            "nested": ["ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789", "harmless"],
        })
    }

    #[test]
    fn redact_value_scrubs_under_secrets_only_and_content_category() {
        for policy in [
            RedactionPolicy::SecretsOnly,
            RedactionPolicy::ContentCategory(ContentRedaction {
                file_content: true,
                file_paths: true,
                tool_output: true,
            }),
        ] {
            let mut value = planted_secret_json();
            redact_value(&mut value, policy);
            let serialized = value.to_string();
            assert!(
                !serialized.contains("AKIAIOSFODNN7EXAMPLE"),
                "AWS key must be scrubbed under {policy:?}"
            );
            assert!(
                !serialized.contains("ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"),
                "GitHub token must be scrubbed under {policy:?}"
            );
            // Benign leaves and object keys survive.
            assert_eq!(value["type"], serde_json::json!("log"));
            assert_eq!(value["nested"][1], serde_json::json!("harmless"));
        }
    }

    #[test]
    fn redact_value_none_is_zero_traversal_and_untouched() {
        // The owner invariant: `None` must not alter a value even when it
        // contains a secret-shaped string.
        let mut value = planted_secret_json();
        let before = value.clone();
        redact_value(&mut value, RedactionPolicy::None);
        assert_eq!(value, before, "None must leave the value byte-identical");
        let serialized = value.to_string();
        assert!(serialized.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(serialized.contains("ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"));
    }

    #[test]
    fn redact_text_scrubs_under_secrets_only_and_content_category() {
        let raw = "deploy key AKIAIOSFODNN7EXAMPLE for prod";
        for policy in [
            RedactionPolicy::SecretsOnly,
            RedactionPolicy::ContentCategory(ContentRedaction::default()),
        ] {
            let out = redact_text(raw, policy);
            assert!(
                !out.contains("AKIAIOSFODNN7EXAMPLE"),
                "secret must be scrubbed under {policy:?}"
            );
            assert!(matches!(out, std::borrow::Cow::Owned(_)));
        }
    }

    #[test]
    fn redact_text_none_returns_borrowed_input_unchanged() {
        let raw = "deploy key AKIAIOSFODNN7EXAMPLE for prod";
        let out = redact_text(raw, RedactionPolicy::None);
        assert_eq!(out, raw, "None must return the input unchanged");
        assert!(
            matches!(out, std::borrow::Cow::Borrowed(_)),
            "None must borrow (zero-overhead), not allocate"
        );
    }

    #[test]
    fn redaction_policy_default_is_none() {
        assert_eq!(RedactionPolicy::default(), RedactionPolicy::None);
    }

    // ── S4 content-category structural pass ──────────────────────────────────

    /// A payload shaped like the public event/diff/file JSON, carrying a path, a
    /// tool `result`, a file `content`, a benign field, and a planted secret.
    fn category_json() -> serde_json::Value {
        serde_json::json!({
            "type": "tool_result",
            "path": "src/secret/deploy.sh",
            "result": "ran deploy for tenant acme",
            "content": "line one\nline two",
            "status": "ok",
            "message": "using AKIAIOSFODNN7EXAMPLE to deploy",
            "files": [{ "path": "src/app.rs", "status": "modified" }],
        })
    }

    #[test]
    fn content_category_scrubs_only_enabled_categories() {
        let mut value = category_json();
        redact_value(
            &mut value,
            RedactionPolicy::ContentCategory(ContentRedaction {
                file_paths: true,
                tool_output: true,
                file_content: true,
            }),
        );
        assert_eq!(value["path"], serde_json::json!(FILE_PATH_REDACTED));
        assert_eq!(value["result"], serde_json::json!(TOOL_OUTPUT_REDACTED));
        assert_eq!(value["content"], serde_json::json!(FILE_CONTENT_REDACTED));
        // Nested files[].path is scrubbed but the sibling status label survives.
        assert_eq!(
            value["files"][0]["path"],
            serde_json::json!(FILE_PATH_REDACTED)
        );
        assert_eq!(value["files"][0]["status"], serde_json::json!("modified"));
        // Benign fields and object keys are untouched.
        assert_eq!(value["type"], serde_json::json!("tool_result"));
        assert_eq!(value["status"], serde_json::json!("ok"));
        // Secrets are always scrubbed, even in non-category fields.
        assert!(!value["message"].as_str().unwrap().contains("AKIAIOSFODNN7EXAMPLE"));
    }

    #[test]
    fn content_category_placeholder_appears_only_when_flag_set() {
        // file_paths on, others off: only the path is a placeholder.
        let mut value = category_json();
        redact_value(
            &mut value,
            RedactionPolicy::ContentCategory(ContentRedaction {
                file_paths: true,
                ..Default::default()
            }),
        );
        assert_eq!(value["path"], serde_json::json!(FILE_PATH_REDACTED));
        // Tool output and content are NOT redacted when their flags are off.
        assert_eq!(
            value["result"],
            serde_json::json!("ran deploy for tenant acme")
        );
        assert_eq!(value["content"], serde_json::json!("line one\nline two"));
    }

    #[test]
    fn content_category_file_paths_false_leaves_path_intact() {
        let mut value = category_json();
        redact_value(
            &mut value,
            RedactionPolicy::ContentCategory(ContentRedaction {
                tool_output: true,
                file_content: true,
                file_paths: false,
            }),
        );
        // Path visible (flag off); the other categories still redacted; secret gone.
        assert_eq!(value["path"], serde_json::json!("src/secret/deploy.sh"));
        assert_eq!(value["files"][0]["path"], serde_json::json!("src/app.rs"));
        assert_eq!(value["result"], serde_json::json!(TOOL_OUTPUT_REDACTED));
        assert_eq!(value["content"], serde_json::json!(FILE_CONTENT_REDACTED));
        assert!(!value["message"].as_str().unwrap().contains("AKIAIOSFODNN7EXAMPLE"));
    }

    #[test]
    fn content_category_scrubs_array_of_paths_and_diff_body() {
        let mut value = serde_json::json!({
            "paths": ["a/one.rs", "b/two.rs"],
            "diff": "@@ -1 +1 @@\n-old\n+new",
        });
        redact_value(
            &mut value,
            RedactionPolicy::ContentCategory(ContentRedaction {
                file_paths: true,
                file_content: true,
                tool_output: false,
            }),
        );
        assert_eq!(value["paths"][0], serde_json::json!(FILE_PATH_REDACTED));
        assert_eq!(value["paths"][1], serde_json::json!(FILE_PATH_REDACTED));
        assert_eq!(value["diff"], serde_json::json!(FILE_CONTENT_REDACTED));
    }

    #[test]
    fn external_share_policy_maps_config_and_scope() {
        use ah_config_types::sharing::{RedactCategories, SharingConfig};

        // Internal / owner ⇒ None (owner invariant), regardless of config.
        let mut cfg = SharingConfig::default();
        assert_eq!(external_share_policy(&cfg, false), RedactionPolicy::None);

        // External + no category ⇒ secrets-only (pre-S4 default).
        assert_eq!(
            external_share_policy(&cfg, true),
            RedactionPolicy::SecretsOnly
        );

        // External + opt-in ⇒ content-category with those flags.
        cfg.redact_categories = RedactCategories {
            file_paths: true,
            tool_output: true,
            file_content: false,
        };
        assert_eq!(
            external_share_policy(&cfg, true),
            RedactionPolicy::ContentCategory(ContentRedaction {
                file_paths: true,
                tool_output: true,
                file_content: false,
            })
        );
        // Owner is still None even with categories opted in.
        assert_eq!(external_share_policy(&cfg, false), RedactionPolicy::None);
    }

    /// Agent Harbor's own credentials — proxy device tokens (`ahpx_`), proxy
    /// service tokens (`ahps_`) and capability tokens (`ahct_`) — are scrubbed
    /// wherever they appear in free text, including inside an error a server
    /// echoed (`specs/Fleet-Observability.md` § 3.1).
    #[test]
    fn agent_harbor_tokens_are_redacted() {
        for token in [
            "ahpx_0123456789abcdefABCDEF",
            "ahps_canary-0123_456",
            "ahct_9f8e7d6c5b4a",
            // Any ASCII graphic character a service token may hold.
            "ahps_with.dots+plus/slash=eq~tilde",
        ] {
            let text = format!(r#"{{"message":"try again; your key {token} is fine"}}"#);
            assert!(contains_known_secret(&text), "{token} is detected");
            let redacted = redact_secrets(&text);
            assert!(!redacted.contains(token), "{token} survived: {redacted}");
            assert!(
                !redacted.contains("ahpx_") && !redacted.contains("ahps_"),
                "{redacted}"
            );
            assert!(redacted.contains("[AH_TOKEN_REDACTED]"), "{redacted}");
            assert!(
                redacted.contains("try again"),
                "the rest of the text stays: {redacted}"
            );
        }
        // Glued to what precedes it (a URL-encoded `=`, another word).
        for glued in ["key%3Dahpx_secret0123", "x_ahps_secret0123"] {
            let redacted = redact_secrets(glued);
            assert!(
                !redacted.contains("secret0123"),
                "{glued} survived: {redacted}"
            );
        }
        // A word that merely starts like one is left alone.
        assert_eq!(redact_secrets("the ahpx prefix"), "the ahpx prefix");
    }

    /// 0.6.18 HF-keyredact: a SQLCipher key literal and the value of any
    /// `PRAGMA key`-family statement are scrubbed by shape, in plain text and
    /// in a JSON-escaped record, while ordinary blobs and look-alike words
    /// pass.
    #[test]
    fn sqlcipher_key_material_is_redacted_by_shape() {
        let hex64 = "0123456789abcdef".repeat(4);
        let hex128 = "FEDCBA9876543210".repeat(8);
        for (input, gone) in [
            (format!("PRAGMA key = \"x'{hex64}'\""), hex64.clone()),
            (format!("near \"x'{hex64}'\": syntax error"), hex64.clone()),
            (format!("pragma REKEY = X'{hex128}'"), hex128.clone()),
            (format!("PRAGMA main.key=x'{hex64}'"), hex64.clone()),
            (
                "PRAGMA key = 'correct horse battery staple'".to_string(),
                "horse".to_string(),
            ),
            (
                "PRAGMA hexkey = 'abcd1234'".to_string(),
                "abcd1234".to_string(),
            ),
            (
                "Pragma Key = passphrase123".to_string(),
                "passphrase123".to_string(),
            ),
            (
                format!(r#"{{"fields":{{"statement":"PRAGMA key = \"x'{hex64}'\""}}}}"#),
                hex64.clone(),
            ),
        ] {
            let out = redact_secret_tokens(&input);
            assert!(!out.contains(gone.as_str()), "{input} -> {out}");
            assert!(
                out.contains("REDACTED"),
                "{input} -> {out}: the scrub says what it removed"
            );
        }
        // The JSON record is still JSON.
        let record =
            format!(r#"{{"fields":{{"statement":"PRAGMA key = \"x'{hex64}'\""}},"level":"WARN"}}"#);
        let scrubbed = redact_secret_tokens(&record);
        let parsed: serde_json::Value = serde_json::from_str(&scrubbed).expect("still JSON");
        assert_eq!(parsed["level"], "WARN", "{scrubbed}");
        // Ordinary data passes.
        for unchanged in [
            "INSERT INTO t VALUES (x'deadbeef')",
            "SELECT hex(x'0123456789abcdef0123456789abcdef')",
            "PRAGMA key_count; PRAGMA keyword_list",
            "the monkey = happy",
        ] {
            assert_eq!(redact_secret_tokens(unchanged), unchanged);
        }
    }
}
