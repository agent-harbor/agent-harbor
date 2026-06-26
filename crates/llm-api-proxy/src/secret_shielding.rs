// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Outbound Secret Shielding — model and surface (milestone M0).
//!
//! This module implements the *model* for Outbound Secret Shielding without any
//! traffic mutation (that is M1/M2). It provides:
//!
//! - [`load_known_values`]: load the exact secret strings declared by a
//!   [`SecretShieldingConfig`] from files/globs, environment variables, and
//!   explicit values, honoring the per-source `min-length` floor.
//! - [`PlaceholderMap`]: a per-session bijective value↔placeholder map and the
//!   placeholder token format (`[AH_TKN_<rand>]`), neutral/opaque/unique/ASCII
//!   and **not** derived from the secret value.
//! - [`ResolvedSecrets`]: the resolved secret set plumbed to the proxy at session
//!   start (wiring only in M0; the request/response transform consumes it in
//!   M1/M2).
//!
//! See `specs/Public/Outbound-Secret-Shielding.md`.

use std::collections::HashMap;

use ah_config_types::secret_shielding::{SecretShieldMode, SecretShieldingConfig, SecretSource};
use base64::Engine as _;

/// Default length/entropy floor applied to declared values when a source group
/// does not specify its own `min-length`.
pub const DEFAULT_MIN_LENGTH: usize = 8;

/// Prefix of every shielding placeholder token.
const PLACEHOLDER_PREFIX: &str = "[AH_TKN_";
const PLACEHOLDER_SUFFIX: &str = "]";

/// Where a particular known secret value came from. Carried for observability —
/// it names the source, never reveals additional value material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretOrigin {
    /// Value side of a `KEY=VALUE` line in a dotenv-style file.
    DotenvFile { path: String, key: String },
    /// Whole-file key material.
    KeyFile { path: String },
    /// Named environment variable.
    Env { name: String },
    /// Explicit literal / secret-store reference declared in the manifest.
    Explicit,
}

/// A single resolved known secret value plus its origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownValue {
    /// The exact secret string to shield.
    pub value: String,
    /// Where the value was loaded from (for observability; never the value).
    pub origin: SecretOrigin,
}

/// Heuristic: a dotenv-style file is one whose non-comment, non-blank lines look
/// like `KEY=VALUE`. Key-material files (PEM, id_rsa, ...) are taken whole.
fn looks_like_dotenv(contents: &str) -> bool {
    let mut saw_line = false;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        saw_line = true;
        // A KEY=VALUE line: an `=` preceded by an identifier-ish key.
        match trimmed.split_once('=') {
            Some((key, _)) => {
                let key = key.trim().trim_start_matches("export ").trim();
                if key.is_empty()
                    || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
                {
                    return false;
                }
            }
            None => return false,
        }
    }
    saw_line
}

/// Strip matching surrounding quotes from a dotenv value.
fn unquote(value: &str) -> &str {
    let v = value.trim();
    if v.len() >= 2 {
        let bytes = v.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return &v[1..v.len() - 1];
        }
    }
    v
}

/// Extract candidate secret values from a single file's contents, given its path.
fn values_from_file(path: &str, contents: &str) -> Vec<KnownValue> {
    if looks_like_dotenv(contents) {
        let mut out = Vec::new();
        for line in contents.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((key, value)) = trimmed.split_once('=') {
                let key = key.trim().trim_start_matches("export ").trim();
                let value = unquote(value);
                if !value.is_empty() {
                    out.push(KnownValue {
                        value: value.to_string(),
                        origin: SecretOrigin::DotenvFile {
                            path: path.to_string(),
                            key: key.to_string(),
                        },
                    });
                }
            }
        }
        out
    } else {
        // Key-material file: shield the whole (trimmed) contents.
        let whole = contents.trim();
        if whole.is_empty() {
            Vec::new()
        } else {
            vec![KnownValue {
                value: whole.to_string(),
                origin: SecretOrigin::KeyFile {
                    path: path.to_string(),
                },
            }]
        }
    }
}

/// Expand a path or glob (with `~` expansion) into concrete file paths.
fn expand_paths(spec: &str) -> Vec<String> {
    let expanded = shellexpand::tilde(spec).to_string();
    // `glob` handles literal paths too (a path with no wildcards matches itself
    // when it exists).
    match glob::glob(&expanded) {
        Ok(paths) => paths
            .filter_map(Result::ok)
            .filter(|p| p.is_file())
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Load the exact known secret strings declared by `config` from all sources.
///
/// Values shorter than the effective `min-length` floor are dropped. Duplicate
/// values are de-duplicated (first origin wins). Missing files/env vars are
/// skipped silently — declaring a source that is absent in a given environment
/// is not an error.
pub fn load_known_values(config: &SecretShieldingConfig) -> Vec<KnownValue> {
    let mut out: Vec<KnownValue> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    let mut push = |kv: KnownValue, min_length: usize| {
        if kv.value.chars().count() < min_length {
            return;
        }
        if seen.insert(kv.value.clone()) {
            out.push(kv);
        }
    };

    for source in &config.secrets {
        let min_length = source.min_length.unwrap_or(DEFAULT_MIN_LENGTH);
        load_source(source, min_length, &mut push);
    }

    out
}

fn load_source(source: &SecretSource, min_length: usize, push: &mut impl FnMut(KnownValue, usize)) {
    // Files / globs.
    for spec in &source.from_files {
        for path in expand_paths(spec) {
            if let Ok(contents) = std::fs::read_to_string(&path) {
                for kv in values_from_file(&path, &contents) {
                    push(kv, min_length);
                }
            }
        }
    }

    // Environment variables.
    for name in &source.from_env {
        if let Ok(value) = std::env::var(name) {
            if !value.is_empty() {
                push(
                    KnownValue {
                        value,
                        origin: SecretOrigin::Env { name: name.clone() },
                    },
                    min_length,
                );
            }
        }
    }

    // Explicit literals / secret-store references. M0 resolves only literals;
    // secret-store reference resolution is layered in alongside the existing
    // credential stores in a later milestone.
    for value in &source.values {
        if !value.is_empty() {
            push(
                KnownValue {
                    value: value.clone(),
                    origin: SecretOrigin::Explicit,
                },
                min_length,
            );
        }
    }
}

/// Per-session bijective map between secret values and stable placeholder tokens.
///
/// The same secret value always maps to the same placeholder for the lifetime of
/// the session (stability preserves model behavior and Anthropic cache prefixes).
/// Tokens are neutral, opaque, unique, ASCII, and **not** derived from the secret
/// value.
#[derive(Debug, Default, Clone)]
pub struct PlaceholderMap {
    value_to_placeholder: HashMap<String, String>,
    placeholder_to_value: HashMap<String, String>,
}

impl PlaceholderMap {
    /// Create an empty map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Mint a fresh, unique, opaque placeholder token not derived from any value.
    fn mint_token(&self) -> String {
        loop {
            // 12 hex chars of randomness: opaque and unique within a session.
            let rand = uuid::Uuid::new_v4().simple().to_string();
            let token = format!("{PLACEHOLDER_PREFIX}{}{PLACEHOLDER_SUFFIX}", &rand[..12]);
            if !self.placeholder_to_value.contains_key(&token) {
                return token;
            }
        }
    }

    /// Return the stable placeholder for `value`, minting one on first use.
    ///
    /// Calling this repeatedly with the same value returns the identical token.
    pub fn placeholder_for(&mut self, value: &str) -> String {
        if let Some(existing) = self.value_to_placeholder.get(value) {
            return existing.clone();
        }
        let token = self.mint_token();
        self.value_to_placeholder.insert(value.to_string(), token.clone());
        self.placeholder_to_value.insert(token.clone(), value.to_string());
        token
    }

    /// Look up the placeholder previously assigned to `value`, if any.
    pub fn get_placeholder(&self, value: &str) -> Option<&str> {
        self.value_to_placeholder.get(value).map(String::as_str)
    }

    /// Reverse a placeholder back to its real secret value (the rehydration
    /// direction consumed in M2).
    pub fn value_for(&self, placeholder: &str) -> Option<&str> {
        self.placeholder_to_value.get(placeholder).map(String::as_str)
    }

    /// Number of distinct shielded values.
    pub fn len(&self) -> usize {
        self.value_to_placeholder.len()
    }

    /// True when no values have been registered.
    pub fn is_empty(&self) -> bool {
        self.value_to_placeholder.is_empty()
    }
}

/// The resolved secret set for a session, plumbed to the proxy at session start.
///
/// In M0 this is wiring only: the proxy holds it but performs no request/response
/// mutation. M1/M2 consume [`Self::placeholders`] and [`Self::known_values`] to
/// tokenize and rehydrate traffic.
#[derive(Debug, Clone)]
pub struct ResolvedSecrets {
    mode: SecretShieldMode,
    patterns: bool,
    known_values: Vec<KnownValue>,
    placeholders: PlaceholderMap,
}

impl ResolvedSecrets {
    /// Resolve a [`SecretShieldingConfig`] into the per-session secret set: load
    /// known values from their sources and pre-assign each a stable placeholder.
    pub fn resolve(config: &SecretShieldingConfig) -> Self {
        let mode = config.effective_mode();
        let patterns = config.effective_patterns();
        let known_values = load_known_values(config);
        let mut placeholders = PlaceholderMap::new();
        for kv in &known_values {
            placeholders.placeholder_for(&kv.value);
        }
        Self {
            mode,
            patterns,
            known_values,
            placeholders,
        }
    }

    /// Shielding mode for the session.
    pub fn mode(&self) -> SecretShieldMode {
        self.mode
    }

    /// Whether the pattern backstop is enabled.
    pub fn patterns_enabled(&self) -> bool {
        self.patterns
    }

    /// The loaded known secret values and their origins.
    pub fn known_values(&self) -> &[KnownValue] {
        &self.known_values
    }

    /// The per-session value↔placeholder map.
    pub fn placeholders(&self) -> &PlaceholderMap {
        &self.placeholders
    }

    /// Mutable access to the placeholder map (M3 pattern hits append here).
    pub fn placeholders_mut(&mut self) -> &mut PlaceholderMap {
        &mut self.placeholders
    }

    /// True when nothing would be shielded (mode off and no known values).
    pub fn is_noop(&self) -> bool {
        self.mode == SecretShieldMode::Off && self.known_values.is_empty()
    }
}

/// JSON-escape `value` the way `serde_json` would, returning the inner string
/// **without** the surrounding quotes. This is the exact byte sequence a secret
/// would have if it appeared inside a JSON string literal that contains escape
/// sequences (e.g. a PEM key with `\n` newlines, or a value with embedded
/// quotes). Returns `None` when the escaped form equals the raw value (no
/// escaping was needed), so we do not register a redundant variant.
fn json_escaped_variant(value: &str) -> Option<String> {
    let quoted = serde_json::to_string(value).ok()?;
    // Strip the surrounding quotes serde_json adds.
    let inner = &quoted[1..quoted.len() - 1];
    if inner == value {
        None
    } else {
        Some(inner.to_string())
    }
}

/// Percent-encode `value` (RFC 3986 `application/x-www-form-urlencoded`-style:
/// every byte that is not an unreserved character becomes `%XX`). Returns `None`
/// when the encoded form equals the raw value (the value was already URL-safe).
fn url_encoded_variant(value: &str) -> Option<String> {
    fn is_unreserved(b: u8) -> bool {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
    }
    let mut out = String::with_capacity(value.len());
    for &b in value.as_bytes() {
        if is_unreserved(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(char::from_digit((b >> 4) as u32, 16).unwrap().to_ascii_uppercase());
            out.push(char::from_digit((b & 0xf) as u32, 16).unwrap().to_ascii_uppercase());
        }
    }
    if out == value { None } else { Some(out) }
}

/// Return the distinct **encoded** representations of `value` that a model or
/// tool might emit in outbound traffic, each of which should tokenize to the
/// SAME placeholder so the secret round-trips regardless of encoding (M5):
///
/// - standard base64 and base64url (no padding) of the raw bytes,
/// - lowercase and uppercase hex of the raw bytes (common for keys/hashes),
/// - URL/percent-encoding,
/// - JSON-escaped form (relevant for PEM/newline/quote-bearing values),
/// - a single-line (whitespace-stripped) form for line-wrapped PEM-like
///   material, so a key whose stored form has hard line breaks is still matched
///   when re-emitted on one line.
///
/// The raw value itself is intentionally **not** included (the caller registers
/// it as the primary pattern); only variants that differ from the raw value are
/// returned, and duplicates are removed. Short values are skipped for the
/// base64/url variants because their encodings are too generic and would raise
/// false positives; the length floor mirrors the shielding `min-length` default.
pub fn encoded_variants(value: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |candidate: String| {
        if candidate != value && !candidate.is_empty() && !out.contains(&candidate) {
            out.push(candidate);
        }
    };

    // base64 / hex variants only for values long enough that their encoding is
    // not generic noise.
    if value.len() >= DEFAULT_MIN_LENGTH {
        let std_b64 = base64::engine::general_purpose::STANDARD.encode(value.as_bytes());
        push(std_b64);
        let url_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.as_bytes());
        push(url_b64);

        // Lowercase and uppercase hex encodings of the raw bytes. Keys, hashes,
        // and binary key material are commonly re-emitted hex-encoded (a model
        // writing a checksum, a token in a hex column, etc.), so register both
        // cases mapping to the same placeholder. Gated on the same length floor
        // as base64 so short values do not spray over-generic hex patterns.
        let hex_lower = hex::encode(value.as_bytes());
        push(hex_lower);
        let hex_upper = hex::encode_upper(value.as_bytes());
        push(hex_upper);

        if let Some(url) = url_encoded_variant(value) {
            push(url);
        }
    }

    if let Some(json) = json_escaped_variant(value) {
        push(json);
    }

    // Line-wrapped / whitespace variant: if the value contains internal
    // whitespace (PEM blocks, multi-line keys), also register the form with all
    // ASCII whitespace removed, so a single-line re-emission still matches.
    let collapsed: String = value.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if collapsed.len() >= DEFAULT_MIN_LENGTH {
        push(collapsed);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::secret_shielding::SecretSource;
    use std::io::Write;

    fn write_file(dir: &std::path::Path, name: &str, contents: &str) -> String {
        let path = dir.join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(contents.as_bytes()).unwrap();
        path.to_string_lossy().into_owned()
    }

    /// Verifies that secret strings are loaded from dotenv-style files
    /// (value side of KEY=VALUE), whole-file key material, environment
    /// variables, and explicit values, and that the min-length floor drops
    /// trivially short declared values.
    #[test]
    fn test_known_value_loading_from_sources() {
        let dir = tempfile::tempdir().unwrap();

        // Dotenv-style file: value side of KEY=VALUE, quotes stripped, comments skipped.
        let env_path = write_file(
            dir.path(),
            ".env",
            "# comment\nexport DATABASE_URL=\"postgres://u:supersecretpw@h/db\"\nSHORT=ab\nAPI_KEY='long-enough-secret-value'\n",
        );

        // Key-material file: whole-file contents (not KEY=VALUE shaped).
        let pem_path = write_file(
            dir.path(),
            "id_rsa.pem",
            "-----BEGIN PRIVATE KEY-----\nMIIBVgIBADANBgkq\n-----END PRIVATE KEY-----\n",
        );

        // Unique env var name to avoid collisions across parallel tests.
        let env_var = format!("AH_SHIELD_TEST_{}", uuid::Uuid::new_v4().simple());
        std::env::set_var(&env_var, "env-provided-secret-1234");

        let config = SecretShieldingConfig {
            mode: Some(SecretShieldMode::On),
            patterns: None,
            secrets: vec![SecretSource {
                from_files: vec![
                    format!("{}/.env", dir.path().to_string_lossy()),
                    pem_path.clone(),
                ],
                from_env: vec![env_var.clone()],
                values: vec!["explicit-literal-secret".to_string(), "x".to_string()],
                min_length: Some(8),
            }],
        };

        let values = load_known_values(&config);
        let strings: Vec<&str> = values.iter().map(|v| v.value.as_str()).collect();

        // Dotenv values present.
        assert!(strings.contains(&"postgres://u:supersecretpw@h/db"));
        assert!(strings.contains(&"long-enough-secret-value"));
        // Short dotenv value SHORT=ab dropped by min-length.
        assert!(!strings.contains(&"ab"));

        // Whole PEM file contents shielded as one value.
        let pem_value = values
            .iter()
            .find(|v| matches!(&v.origin, SecretOrigin::KeyFile { path } if path == &pem_path))
            .expect("pem key-material value loaded");
        assert!(pem_value.value.contains("BEGIN PRIVATE KEY"));

        // Env var value present with Env origin.
        assert!(values.iter().any(|v| v.value == "env-provided-secret-1234"
            && matches!(&v.origin, SecretOrigin::Env { name } if name == &env_var)));

        // Explicit literal present; short explicit "x" dropped by min-length.
        assert!(strings.contains(&"explicit-literal-secret"));
        assert!(!strings.contains(&"x"));

        // Sanity: the .env path was actually read.
        assert!(std::path::Path::new(&env_path).exists());

        std::env::remove_var(&env_var);
    }

    /// Verifies that each distinct secret maps to a stable, unique placeholder for
    /// the session and that the mapping is reversible (bijective).
    #[test]
    fn test_placeholder_map_bijective_stable() {
        let mut map = PlaceholderMap::new();

        let secret_a = "postgres://user:pw@host/db";
        let secret_b = "sk-test-AAAA1111BBBB2222";

        let p_a1 = map.placeholder_for(secret_a);
        let p_b = map.placeholder_for(secret_b);
        let p_a2 = map.placeholder_for(secret_a);

        // Stability: same value always yields the same token.
        assert_eq!(p_a1, p_a2);
        // Uniqueness: distinct values get distinct tokens.
        assert_ne!(p_a1, p_b);
        assert_eq!(map.len(), 2);

        // Token format: neutral, opaque, ASCII, bracketed, with the AH_TKN_ prefix.
        for token in [&p_a1, &p_b] {
            assert!(token.starts_with("[AH_TKN_"), "token: {token}");
            assert!(token.ends_with(']'), "token: {token}");
            assert!(token.is_ascii(), "token must be ASCII: {token}");
            // Not derived from the secret value: no value substring leaks in.
            assert!(!token.contains("postgres"));
            assert!(!token.contains("sk-test"));
            // No sensitive-type label in the token.
            let lower = token.to_ascii_lowercase();
            assert!(!lower.contains("secret"));
            assert!(!lower.contains("key"));
            assert!(!lower.contains("password"));
        }

        // Bijection: forward then reverse recovers the original value.
        assert_eq!(map.value_for(&p_a1), Some(secret_a));
        assert_eq!(map.value_for(&p_b), Some(secret_b));
        assert_eq!(map.get_placeholder(secret_a), Some(p_a1.as_str()));
        assert_eq!(map.value_for("[AH_TKN_nonexistent]"), None);

        // ResolvedSecrets pre-assigns placeholders for all loaded values.
        let config = SecretShieldingConfig {
            mode: Some(SecretShieldMode::On),
            patterns: Some(true),
            secrets: vec![SecretSource {
                values: vec![secret_a.to_string(), secret_b.to_string()],
                min_length: Some(8),
                ..Default::default()
            }],
        };
        let resolved = ResolvedSecrets::resolve(&config);
        assert_eq!(resolved.mode(), SecretShieldMode::On);
        assert!(resolved.patterns_enabled());
        assert_eq!(resolved.placeholders().len(), 2);
        assert!(resolved.placeholders().get_placeholder(secret_a).is_some());
        assert!(!resolved.is_noop());
    }
}
