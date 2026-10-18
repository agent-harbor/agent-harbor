// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Redaction utilities for removing sensitive information from evidence bundles.
//!
//! This module provides functions to redact sensitive data such as API keys,
//! tokens, passwords, and credentials from evidence bundles before they are
//! transmitted to external systems (such as LLMs).
//!
//! # Security Considerations
//!
//! - **Always redact** before sending bundles to external services.
//! - **Pattern matching is best-effort** - new token formats may not be caught.
//! - **Review redaction logs** periodically to identify missed patterns.
//! - **Redaction is irreversible** - the original data cannot be recovered.
//!
//! # Supported Patterns
//!
//! The following sensitive patterns are redacted:
//!
//! - API keys and secrets (general patterns like `api_key=...`)
//! - Bearer JWT tokens
//! - GitHub personal access tokens (`ghp_...`)
//! - OpenAI API keys (`sk-...`)
//! - AWS access key IDs (`AKIA...`)
//! - URL credentials (`https://user:pass@...`)
//! - Anthropic API keys (`sk-ant-...`)
//! - Azure connection strings
//! - SSH private key headers
//!
//! # Example
//!
//! ```
//! use ah_hang_diag::evidence::redact_string;
//!
//! let sensitive = "API_KEY=abc123secret";
//! let redacted = redact_string(sensitive);
//! assert!(!redacted.contains("abc123secret"));
//! ```

use regex::Regex;
use std::sync::LazyLock;

use super::bundle::HangEvidenceBundle;

/// Redaction patterns and their replacements.
///
/// Each tuple contains:
/// 1. A regex pattern to match sensitive data
/// 2. A replacement string (may use capture groups)
///
/// Patterns are designed to be conservative - they may produce false positives
/// but should not miss actual secrets.
///
/// References:
/// - GitHub token format: <https://github.blog/2021-04-05-behind-githubs-new-authentication-token-formats/>
/// - AWS credentials format: <https://docs.aws.amazon.com/IAM/latest/UserGuide/reference-arns.html>
/// - JWT structure: <https://www.rfc-editor.org/rfc/rfc7519>
const REDACTION_PATTERNS: &[(&str, &str)] = &[
    // General API key/secret/password patterns (key=value or key:value format)
    // Matches patterns like: api_key=secret123, API-KEY: abc, token=xyz, etc.
    (
        r"(?i)(api[_-]?key|token|secret|password|passwd|pwd|auth|credential)\s*[=:]\s*\S+",
        "$1=[REDACTED]",
    ),
    // Bearer tokens with JWT format (three base64url sections separated by dots)
    // JWT: header.payload.signature
    (
        r"Bearer\s+[A-Za-z0-9\-_]+\.[A-Za-z0-9\-_]+\.[A-Za-z0-9\-_]+",
        "Bearer [JWT_REDACTED]",
    ),
    // GitHub personal access tokens (classic and fine-grained)
    // Classic: ghp_ followed by 36 alphanumeric characters
    // Fine-grained: github_pat_ followed by alphanumeric characters
    (r"ghp_[A-Za-z0-9]{36}", "[GITHUB_TOKEN_REDACTED]"),
    (r"github_pat_[A-Za-z0-9_]{22,}", "[GITHUB_PAT_REDACTED]"),
    // OpenAI API keys (sk- followed by 48 alphanumeric characters)
    // Format documented in OpenAI API reference
    (r"sk-[A-Za-z0-9]{48}", "[OPENAI_KEY_REDACTED]"),
    // OpenAI project keys (newer format with proj prefix)
    (
        r"sk-proj-[A-Za-z0-9\-_]{50,}",
        "[OPENAI_PROJECT_KEY_REDACTED]",
    ),
    // Anthropic API keys (sk-ant- followed by alphanumeric characters)
    (r"sk-ant-[A-Za-z0-9\-_]{90,}", "[ANTHROPIC_KEY_REDACTED]"),
    // AWS access key IDs (start with AKIA followed by 16 uppercase alphanumeric)
    // See AWS IAM documentation for format specification
    (r"AKIA[A-Z0-9]{16}", "[AWS_KEY_REDACTED]"),
    // AWS secret access keys (40 character base64-like strings often near AKIA)
    (
        r"(?i)(aws_secret_access_key\s*[=:]\s*)[A-Za-z0-9/+=]{40}",
        "$1[AWS_SECRET_REDACTED]",
    ),
    // URL credentials (https://user:password@host)
    // Captures the protocol and replaces user:pass portion
    (URL_CREDENTIALS_PATTERN, "$1[CREDENTIALS]@"),
    // Azure connection strings
    (
        r"(?i)(DefaultEndpointsProtocol|AccountKey|SharedAccessSignature)\s*=\s*[^;]+",
        "$1=[AZURE_REDACTED]",
    ),
    // SSH private key markers (BEGIN/END RSA/DSA/EC/OPENSSH PRIVATE KEY)
    (
        r"-----BEGIN\s+(RSA|DSA|EC|OPENSSH)\s+PRIVATE\s+KEY-----",
        "[SSH_PRIVATE_KEY_REDACTED]",
    ),
    // Generic hex tokens that look like secrets (32+ hex characters, often prefixed)
    // This is intentionally conservative to avoid false positives on hashes
    (
        r"(?i)(x-api-key|authorization|x-auth-token)\s*[=:]\s*[A-Fa-f0-9]{32,}",
        "$1=[HEX_TOKEN_REDACTED]",
    ),
    // Slack tokens (xoxb-, xoxp-, xoxa-)
    (r"xox[bpa]-[A-Za-z0-9\-]+", "[SLACK_TOKEN_REDACTED]"),
    // Stripe API keys
    (r"sk_live_[A-Za-z0-9]{24,}", "[STRIPE_KEY_REDACTED]"),
    (r"sk_test_[A-Za-z0-9]{24,}", "[STRIPE_TEST_KEY_REDACTED]"),
    // Generic base64-encoded secrets in common header formats
    (
        r"(?i)(basic\s+)[A-Za-z0-9+/]{20,}={0,2}",
        "$1[BASIC_AUTH_REDACTED]",
    ),
];

/// The pattern for credentials in a URL (`https://user:password@host`), the
/// one [`RedactionPolicy::redact_credentials_in_urls`] can switch off.
const URL_CREDENTIALS_PATTERN: &str = r"(https?://)[^:]+:[^@]+@";

/// Compiled redaction patterns for efficient repeated use.
///
/// Patterns are compiled once and reused for all redaction operations.
static COMPILED_PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    REDACTION_PATTERNS
        .iter()
        .filter_map(|(pattern, replacement)| {
            match Regex::new(pattern) {
                Ok(re) => Some((re, *replacement)),
                Err(_e) => {
                    // Silently skip invalid patterns. This should never happen
                    // with our static patterns - the test_compiled_patterns_valid
                    // test verifies all patterns compile successfully.
                    //
                    // In a production scenario, if a pattern somehow fails,
                    // we degrade gracefully by skipping it rather than crashing.
                    None
                }
            }
        })
        .collect()
});

/// Redacts sensitive information from a string.
///
/// This function applies all redaction patterns to the input string,
/// replacing matches with appropriate placeholders.
///
/// # Arguments
///
/// * `input` - The string to redact.
///
/// # Returns
///
/// A new string with sensitive information replaced by placeholders.
///
/// # Example
///
/// ```
/// use ah_hang_diag::evidence::redact_string;
///
/// let input = "Authorization: Bearer eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiYWRtaW4iOnRydWUsImlhdCI6MTYwOTQ1OTIwMCwiZXhwIjoxNjA5NDYyODAwfQ.abc123";
/// let redacted = redact_string(input);
/// assert!(redacted.contains("[JWT_REDACTED]"));
/// ```
pub fn redact_string(input: &str) -> String {
    let mut result = input.to_string();

    for (pattern, replacement) in COMPILED_PATTERNS.iter() {
        result = pattern.replace_all(&result, *replacement).to_string();
    }

    result
}

/// Replacement for a private network address when
/// [`RedactionPolicy::redact_private_ips`] is on.
pub const PRIVATE_IP_REDACTED: &str = "[PRIVATE_IP]";

/// Private-address patterns in free text, applied only under
/// [`RedactionPolicy::redact_private_ips`] (`specs/Agent-Anti-Halting.md`
/// § "Evidence Redaction Policy": "Private IPs/hostnames (optional,
/// configurable)"). The spec lists `10/8` and `192.168/16`; the rest of
/// RFC 1918 (`172.16/12`), IPv4 link-local, carrier-grade NAT (RFC 6598) and
/// IPv6 unique-local / link-local addresses identify the same private
/// networks and are redacted with them.
///
/// References: RFC 1918 <https://www.rfc-editor.org/rfc/rfc1918>, RFC 6598
/// <https://www.rfc-editor.org/rfc/rfc6598>, RFC 4193
/// <https://www.rfc-editor.org/rfc/rfc4193>.
const PRIVATE_IP_PATTERNS: &[&str] = &[
    r"\b10\.\d{1,3}\.\d{1,3}\.\d{1,3}\b",
    r"\b192\.168\.\d{1,3}\.\d{1,3}\b",
    r"\b172\.(?:1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3}\b",
    r"\b169\.254\.\d{1,3}\.\d{1,3}\b",
    r"\b100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}\b",
    r"(?i)\b(?:f[cd][0-9a-f]{2}|fe[89ab][0-9a-f]):[0-9a-f:]*[0-9a-f]\b",
];

static COMPILED_PRIVATE_IP_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    PRIVATE_IP_PATTERNS
        .iter()
        .filter_map(|pattern| Regex::new(pattern).ok())
        .collect()
});

/// A project-specific redaction (`[anti_halting.redaction] custom_patterns`):
/// every match of the regular expression `pattern` is replaced by
/// `replacement` (which may refer to capture groups, `$1`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CustomRedactionPattern {
    /// The regular expression (<https://docs.rs/regex/latest/regex/#syntax>).
    pub pattern: String,
    /// What a match becomes.
    pub replacement: String,
}

/// What [`redact_evidence_bundle_with`] redacts beyond the credential
/// patterns, secret-carrying arguments and credential-file paths it always
/// redacts — `[anti_halting.redaction]` in the configuration.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RedactionPolicy {
    /// Replace private network addresses — in socket endpoints and in free
    /// text — with [`PRIVATE_IP_REDACTED`]. Off by default: the spec keeps
    /// them because they are often what a network hang is diagnosed by.
    pub redact_private_ips: bool,
    /// Redact credentials in URLs (`https://user:password@host`). Default
    /// true.
    pub redact_credentials_in_urls: bool,
    /// Project-specific patterns, applied after the built-in ones. One that
    /// is not a valid regular expression is skipped (the configuration
    /// layer reports it).
    pub custom_patterns: Vec<CustomRedactionPattern>,
    /// Path fragments that, beside the built-in ones (`.env`,
    /// `credentials`, `id_rsa`, …), mark a path as naming a secret: such a
    /// path is withheld ([`SENSITIVE_PATH_REDACTED`]). Compared
    /// case-insensitively.
    pub sensitive_paths: Vec<String>,
}

impl Default for RedactionPolicy {
    fn default() -> Self {
        Self {
            redact_private_ips: false,
            redact_credentials_in_urls: true,
            custom_patterns: Vec::new(),
            sensitive_paths: Vec::new(),
        }
    }
}

impl RedactionPolicy {
    /// The policy with private addresses redacted.
    #[must_use]
    pub fn with_private_ips_redacted(mut self, redact: bool) -> Self {
        self.redact_private_ips = redact;
        self
    }

    /// The policy with `pattern` redacted to `replacement` as well.
    #[must_use]
    pub fn with_custom_pattern(
        mut self,
        pattern: impl Into<String>,
        replacement: impl Into<String>,
    ) -> Self {
        self.custom_patterns.push(CustomRedactionPattern {
            pattern: pattern.into(),
            replacement: replacement.into(),
        });
        self
    }

    /// The policy with paths containing `fragment` withheld as well.
    #[must_use]
    pub fn with_sensitive_path(mut self, fragment: impl Into<String>) -> Self {
        self.sensitive_paths.push(fragment.into());
        self
    }

    /// The custom patterns that compile, with their replacements.
    fn compiled_custom_patterns(&self) -> Vec<(Regex, &str)> {
        self.custom_patterns
            .iter()
            .filter_map(|custom| {
                Regex::new(&custom.pattern)
                    .ok()
                    .map(|regex| (regex, custom.replacement.as_str()))
            })
            .collect()
    }
}

/// [`redact_string`] under `policy`: the built-in patterns (the URL
/// credentials one unless switched off), the custom patterns, and the
/// private-address patterns when `policy` asks.
pub fn redact_text(input: &str, policy: &RedactionPolicy) -> String {
    let mut result = input.to_string();
    for (pattern, replacement) in COMPILED_PATTERNS.iter() {
        if !policy.redact_credentials_in_urls && pattern.as_str() == URL_CREDENTIALS_PATTERN {
            continue;
        }
        result = pattern.replace_all(&result, *replacement).into_owned();
    }
    for (pattern, replacement) in policy.compiled_custom_patterns() {
        result = pattern.replace_all(&result, replacement).into_owned();
    }
    if policy.redact_private_ips {
        for pattern in COMPILED_PRIVATE_IP_PATTERNS.iter() {
            result = pattern.replace_all(&result, PRIVATE_IP_REDACTED).into_owned();
        }
    }
    result
}

/// Whether `ip` belongs to a private network (see [`PRIVATE_IP_PATTERNS`]).
/// Loopback and public addresses are not private: loopback names no network
/// and a public address is already public.
pub fn is_private_ip(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_private() || v4.is_link_local() || (a == 100 && (64..=127).contains(&b))
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_private_ip(&std::net::IpAddr::V4(mapped));
            }
            let first = v6.segments()[0];
            // fc00::/7 (unique local) and fe80::/10 (link-local).
            (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Redact one socket endpoint as it is recorded in a bundle: an `ip:port` or
/// `[ip6]:port` Internet endpoint, or a Unix socket path.
///
/// An Internet endpoint carries no credential, so only its address can be
/// redacted, and only under `policy` — the port is kept, since it is what
/// says which service the command was blocked on. A Unix socket path is a
/// path like any other: a credential-looking one is withheld and the rest go
/// through the credential patterns.
pub fn redact_socket_endpoint(endpoint: &str, policy: &RedactionPolicy) -> String {
    if let Ok(address) = endpoint.parse::<std::net::SocketAddr>() {
        if policy.redact_private_ips && is_private_ip(&address.ip()) {
            return format!("{PRIVATE_IP_REDACTED}:{}", address.port());
        }
        return endpoint.to_string();
    }
    if let Ok(ip) = endpoint.parse::<std::net::IpAddr>() {
        if policy.redact_private_ips && is_private_ip(&ip) {
            return PRIVATE_IP_REDACTED.to_string();
        }
        return endpoint.to_string();
    }
    if looks_like_secret_path_with(endpoint, policy) {
        return SENSITIVE_PATH_REDACTED.to_string();
    }
    redact_text(endpoint, policy)
}

/// Redacts sensitive information from an evidence bundle in place.
///
/// This function modifies the bundle directly, redacting sensitive data from:
/// - The command string
/// - All output sample lines (head and tail)
/// - All evidence strings in the classification
/// - All thread detail strings
///
/// # Arguments
///
/// * `bundle` - The evidence bundle to redact.
///
/// # Example
///
/// ```ignore
/// use ah_hang_diag::evidence::{HangEvidenceBundle, redact_evidence_bundle};
/// use ah_hang_diag::Classification;
///
/// let mut bundle = HangEvidenceBundle::new(1234, Classification::unknown());
/// bundle.command = Some("curl -H 'Authorization: Bearer secret123'".to_string());
///
/// redact_evidence_bundle(&mut bundle);
///
/// assert!(!bundle.command.unwrap().contains("secret123"));
/// ```
pub fn redact_evidence_bundle(bundle: &mut HangEvidenceBundle) {
    redact_evidence_bundle_with(bundle, &RedactionPolicy::default());
}

/// [`redact_evidence_bundle`] under `policy` (`[anti_halting.redaction]`).
///
/// Everything a bundle quotes from the stalled command or its machine goes
/// through the credential patterns: the command, the output sample, the
/// classification's evidence and thread details, degradation reasons, the
/// process tree's arguments, descriptor paths, runtime dumps, level outcomes,
/// stack frames — and the **socket endpoints** of L3's network diagnostics and
/// of the focus process's descriptors, which a phase-1 bundle persisted as
/// captured. A credential-looking executable, descriptor or Unix socket path
/// is withheld. With [`RedactionPolicy::redact_private_ips`] private network
/// addresses are replaced too, in endpoints and in free text alike.
pub fn redact_evidence_bundle_with(bundle: &mut HangEvidenceBundle, policy: &RedactionPolicy) {
    let text = |value: &str| redact_text(value, policy);

    if let Some(ref command) = bundle.command {
        bundle.command = Some(text(command));
    }

    if let Some(ref mut output) = bundle.output_sample {
        for line in output.head.iter_mut().chain(output.tail.iter_mut()) {
            *line = text(line);
        }
    }

    for evidence in &mut bundle.classification.evidence {
        *evidence = text(evidence);
    }

    for thread in &mut bundle.classification.threads {
        if let Some(ref details) = thread.details {
            thread.details = Some(text(details));
        }
    }

    // Degradation reasons can quote paths and other process state.
    for reason in &mut bundle.degradation_reasons {
        *reason = text(reason);
    }

    // The process tree: arguments are where secrets are passed on a command
    // line, and executable paths can name credential files.
    for process in &mut bundle.process_tree {
        process.cmdline = redact_args_with(&process.cmdline, policy);
        let exe = process.exe.to_string_lossy().into_owned();
        if looks_like_secret_path_with(&exe, policy) {
            process.exe = SENSITIVE_PATH_REDACTED.into();
        }
    }

    // Descriptor paths: a credential file the command has open is named but
    // not revealed. A socket descriptor's endpoints are redacted as such.
    for fd in &mut bundle.descriptors {
        if let Some(path) = &fd.path {
            fd.path = Some(if looks_like_secret_path_with(path, policy) {
                SENSITIVE_PATH_REDACTED.to_string()
            } else {
                text(path)
            });
        }
        if let Some(socket) = &mut fd.socket_info {
            for endpoint in [&mut socket.local_addr, &mut socket.remote_addr] {
                if let Some(address) = endpoint.as_deref() {
                    *endpoint = Some(redact_socket_endpoint(address, policy));
                }
            }
        }
    }

    // L3's socket table.
    if let Some(network) = &mut bundle.network {
        for socket in &mut network.sockets {
            for endpoint in [&mut socket.local, &mut socket.remote] {
                if let Some(address) = endpoint.as_deref() {
                    *endpoint = Some(redact_socket_endpoint(address, policy));
                }
            }
        }
    }

    // Runtime dumps quote program state, which can include credentials.
    for diagnostic in &mut bundle.runtime_diagnostics {
        diagnostic.content = text(&diagnostic.content);
    }

    // Level outcomes carry error text, which can quote paths and arguments.
    for level in &mut bundle.levels {
        level.outcome = text(&level.outcome);
    }

    // Stack frames are symbol names; a symbol never carries a credential,
    // but the thread labels next to them are free text.
    if let Some(stacks) = &mut bundle.stacks {
        for thread in &mut stacks.threads {
            for frame in &mut thread.top_frames {
                *frame = text(frame);
            }
        }
    }
}

/// Replacement for a path that looks like a credential file.
pub const SENSITIVE_PATH_REDACTED: &str = "[SENSITIVE_PATH_REDACTED]";

/// Whether `path` looks like it names a credential file
/// (`specs/Agent-Anti-Halting.md` § "Evidence Redaction Policy").
pub fn looks_like_secret_path(path: &str) -> bool {
    const SECRET_PATTERNS: &[&str] = &[
        ".env",
        "credentials",
        "secrets",
        ".pem",
        ".key",
        "id_rsa",
        "id_ed25519",
        "id_ecdsa",
        ".netrc",
        ".aws/credentials",
        ".npmrc",
        ".pypirc",
    ];
    let lower = path.to_ascii_lowercase();
    SECRET_PATTERNS.iter().any(|pattern| lower.contains(pattern))
}

/// [`looks_like_secret_path`], or `path` contains one of `policy`'s
/// [`RedactionPolicy::sensitive_paths`].
pub fn looks_like_secret_path_with(path: &str, policy: &RedactionPolicy) -> bool {
    if looks_like_secret_path(path) {
        return true;
    }
    let lower = path.to_ascii_lowercase();
    policy
        .sensitive_paths
        .iter()
        .filter(|fragment| !fragment.is_empty())
        .any(|fragment| lower.contains(&fragment.to_ascii_lowercase()))
}

/// Option names whose **next** argument is a secret value
/// (`--password hunter2`, `--token ghp_...`), compared without leading
/// dashes and case-insensitively.
const SECRET_FLAG_NAMES: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "pass",
    "token",
    "secret",
    "api-key",
    "api_key",
    "apikey",
    "auth",
    "auth-token",
    "access-token",
    "access-key",
    "secret-key",
    "private-key",
    "credential",
    "credentials",
    "client-secret",
];

/// Redact a command's argument vector: every argument through
/// [`redact_string`], and the value following a secret-carrying option
/// (`--password <value>`) replaced outright, since a bare value matches no
/// pattern.
pub fn redact_args(args: &[String]) -> Vec<String> {
    redact_args_with(args, &RedactionPolicy::default())
}

/// [`redact_args`] under `policy`.
pub fn redact_args_with(args: &[String], policy: &RedactionPolicy) -> Vec<String> {
    let mut redacted = Vec::with_capacity(args.len());
    let mut hide_next = false;
    for arg in args {
        if hide_next {
            redacted.push("[REDACTED]".to_string());
            hide_next = false;
            continue;
        }
        let name = arg.trim_start_matches('-').to_ascii_lowercase();
        hide_next = arg.starts_with('-') && SECRET_FLAG_NAMES.contains(&name.as_str());
        redacted.push(redact_text(arg, policy));
    }
    redacted
}

/// Creates a redacted copy of an evidence bundle.
///
/// Unlike `redact_evidence_bundle`, this function returns a new bundle
/// and leaves the original unchanged.
///
/// # Arguments
///
/// * `bundle` - The evidence bundle to redact.
///
/// # Returns
///
/// A new evidence bundle with sensitive information redacted.
pub fn redact_evidence_bundle_copy(bundle: &HangEvidenceBundle) -> HangEvidenceBundle {
    let mut copy = bundle.clone();
    redact_evidence_bundle(&mut copy);
    copy
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BlockedCategory;
    use crate::classification::Classification;
    use crate::evidence::OutputSample;

    #[test]
    fn test_redact_api_key() {
        let inputs = [
            ("API_KEY=abc123secret", "API_KEY=[REDACTED]"),
            ("api-key: supersecret", "api-key=[REDACTED]"),
            ("token=mytoken123", "token=[REDACTED]"),
            ("password: hunter2", "password=[REDACTED]"),
            ("secret=verysecret", "secret=[REDACTED]"),
        ];

        for (input, expected) in &inputs {
            let result = redact_string(input);
            assert!(
                result.contains("[REDACTED]"),
                "Failed to redact '{}', got '{}'",
                input,
                result
            );
            assert_eq!(&result, *expected, "Unexpected redaction for '{}'", input);
        }
    }

    #[test]
    fn test_redact_github_token() {
        // Classic token (ghp_) - standalone, not in key=value format
        let classic = "Using ghp_abcdefghijklmnopqrstuvwxyz0123456789 for auth";
        let result = redact_string(classic);
        assert!(
            result.contains("[GITHUB_TOKEN_REDACTED]"),
            "Failed to redact GitHub classic token: {}",
            result
        );
        assert!(!result.contains("ghp_"));

        // Fine-grained token (github_pat_) - standalone
        let fine_grained = "Found github_pat_1234567890abcdefghij_1234567890 in config";
        let result = redact_string(fine_grained);
        assert!(
            result.contains("[GITHUB_PAT_REDACTED]"),
            "Failed to redact GitHub fine-grained token: {}",
            result
        );

        // When in key=value format, general pattern catches it (still secure)
        let as_env = "GITHUB_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let result = redact_string(as_env);
        // Either redaction is acceptable - security is maintained
        assert!(
            result.contains("[REDACTED]") || result.contains("[GITHUB_TOKEN_REDACTED]"),
            "Failed to redact GitHub token in env format: {}",
            result
        );
        assert!(!result.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"));
    }

    #[test]
    fn test_redact_jwt() {
        let jwt = "Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        let result = redact_string(jwt);
        assert!(
            result.contains("[JWT_REDACTED]"),
            "Failed to redact JWT: {}",
            result
        );
        assert!(!result.contains("eyJ"));
    }

    #[test]
    fn test_redact_url_creds() {
        let url = "Connecting to https://user:password123@example.com/api";
        let result = redact_string(url);
        assert!(
            result.contains("[CREDENTIALS]@"),
            "Failed to redact URL credentials: {}",
            result
        );
        assert!(!result.contains("password123"));
        assert!(result.contains("example.com"));
    }

    #[test]
    fn test_redact_openai_key() {
        // OpenAI key format: sk- followed by exactly 48 alphanumeric characters
        // Standalone key (not in key=value format)
        let key = "Found sk-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa in logs";
        let result = redact_string(key);
        assert!(
            result.contains("[OPENAI_KEY_REDACTED]"),
            "Failed to redact OpenAI key: {}",
            result
        );
        assert!(!result.contains("sk-aaaa"));

        // In env format - general pattern catches it (still secure)
        let env_key = "OPENAI_API_KEY=sk-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let result = redact_string(env_key);
        assert!(
            result.contains("[REDACTED]"),
            "Failed to redact OpenAI env key: {}",
            result
        );
        assert!(!result.contains("sk-aaaa"));
    }

    #[test]
    fn test_redact_aws_key() {
        let key = "AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE";
        let result = redact_string(key);
        assert!(
            result.contains("[AWS_KEY_REDACTED]"),
            "Failed to redact AWS key: {}",
            result
        );
        assert!(!result.contains("AKIAIOSFODNN7EXAMPLE"));
    }

    #[test]
    fn test_redact_anthropic_key() {
        // Anthropic key format: sk-ant- followed by 90+ alphanumeric/dash/underscore chars
        // Generate a key with exactly 90 characters after sk-ant-
        let key = "Using sk-ant-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa for API";
        let result = redact_string(key);
        assert!(
            result.contains("[ANTHROPIC_KEY_REDACTED]"),
            "Failed to redact Anthropic key: {}",
            result
        );
        assert!(!result.contains("sk-ant-aaaa"));
    }

    #[test]
    fn test_redact_preserves_non_sensitive() {
        let safe_text = "This is a normal log message with no secrets.";
        let result = redact_string(safe_text);
        assert_eq!(result, safe_text, "Non-sensitive text was modified");

        let code_output = "Processing file: /home/user/project/src/main.rs";
        let result = redact_string(code_output);
        assert_eq!(result, code_output, "File path was incorrectly modified");
    }

    #[test]
    fn test_redact_multiple_patterns() {
        let multi = "Using API_KEY=secret123 with token ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let result = redact_string(multi);
        assert!(result.contains("[REDACTED]"));
        assert!(result.contains("[GITHUB_TOKEN_REDACTED]"));
        assert!(!result.contains("secret123"));
    }

    #[test]
    fn test_redact_evidence_bundle() {
        let mut classification = Classification::new(BlockedCategory::Interactive, 0.95);
        classification.evidence = vec![
            "Process waiting for input".to_string(),
            "Found token=secret123 in env".to_string(),
        ];

        let mut bundle = HangEvidenceBundle::new(1234, classification);
        bundle.command = Some("curl -H 'Authorization: Bearer eyJ.eyJ.sig'".to_string());
        bundle.output_sample = Some(OutputSample::new(
            vec!["Using api_key=mykey".to_string()],
            vec!["Done".to_string()],
            2,
            30,
        ));

        redact_evidence_bundle(&mut bundle);

        // Check command was redacted
        let command = bundle.command.as_deref().unwrap_or("");
        assert!(
            command.contains("[JWT_REDACTED]"),
            "Command not redacted: {}",
            command
        );

        // Check output was redacted
        let output = bundle.output_sample.as_ref();
        assert!(output.is_some());
        let output = output.map(|s| s.head[0].as_str()).unwrap_or("");
        assert!(
            output.contains("[REDACTED]"),
            "Output head not redacted: {}",
            output
        );

        // Check evidence was redacted
        assert!(bundle.classification.evidence[1].contains("[REDACTED]"));
    }

    #[test]
    fn test_redact_bundle_copy() {
        let classification = Classification::new(BlockedCategory::Interactive, 0.95);
        let mut original = HangEvidenceBundle::new(1234, classification);
        original.command = Some("token=secret".to_string());

        let redacted = redact_evidence_bundle_copy(&original);

        // Original should be unchanged
        assert_eq!(original.command, Some("token=secret".to_string()));

        // Copy should be redacted
        assert!(redacted.command.as_ref().is_some_and(|c| c.contains("[REDACTED]")));
    }

    #[test]
    fn test_redact_slack_token() {
        // Standalone Slack token (not in key=value format)
        let token = "Using xoxb-123456789012-1234567890123-abcdefghij for Slack";
        let result = redact_string(token);
        assert!(
            result.contains("[SLACK_TOKEN_REDACTED]"),
            "Failed to redact Slack token: {}",
            result
        );
        assert!(!result.contains("xoxb-"));

        // In env format - general pattern catches it (still secure)
        let env_token = "SLACK_TOKEN=xoxb-123456789012-1234567890123-abcdefghij";
        let result = redact_string(env_token);
        assert!(
            result.contains("[REDACTED]"),
            "Failed to redact Slack env token: {}",
            result
        );
        assert!(!result.contains("xoxb-123456789012-1234567890123-abcdefghij"));
    }

    #[test]
    fn test_redact_stripe_key() {
        let live = "stripe_key=sk_live_abcdefghijklmnopqrstuvwx";
        let result = redact_string(live);
        assert!(
            result.contains("[STRIPE_KEY_REDACTED]"),
            "Failed to redact Stripe live key: {}",
            result
        );

        let test = "stripe_key=sk_test_abcdefghijklmnopqrstuvwx";
        let result = redact_string(test);
        assert!(
            result.contains("[STRIPE_TEST_KEY_REDACTED]"),
            "Failed to redact Stripe test key: {}",
            result
        );
    }

    #[test]
    fn test_redact_basic_auth() {
        let auth = "Authorization: basic dXNlcm5hbWU6cGFzc3dvcmQ=";
        let result = redact_string(auth);
        assert!(
            result.contains("[BASIC_AUTH_REDACTED]"),
            "Failed to redact Basic auth: {}",
            result
        );
    }

    /// A secret passed as the value of a separate argument is hidden, a
    /// `key=value` one is redacted in place, and ordinary arguments survive.
    #[test]
    fn test_redact_args_hides_secret_option_values() {
        let args: Vec<String> = [
            "deploy",
            "--password",
            "hunter2",
            "--region",
            "eu-west-1",
            "--token=ghp_abcdefghijklmnopqrstuvwxyz0123456789",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        let redacted = redact_args(&args);
        assert_eq!(redacted[0], "deploy");
        assert_eq!(redacted[1], "--password");
        assert_eq!(redacted[2], "[REDACTED]");
        assert_eq!(redacted[4], "eu-west-1");
        assert!(!redacted.iter().any(|arg| arg.contains("hunter2") || arg.contains("ghp_")));
    }

    /// The engine-captured parts of a bundle are redacted too: argv in the
    /// process tree, credential-file paths, runtime dumps and level outcomes.
    #[test]
    fn test_redact_engine_evidence() {
        use crate::evidence::{DiagnosticLevel, LevelRecord};
        use crate::runtime::{DiagnosticType, RuntimeDiagnostic};
        use ah_proc_inspect::{FdInfo, ProcessInfo};

        let mut bundle =
            HangEvidenceBundle::new(42, Classification::new(BlockedCategory::Interactive, 0.9));
        let mut process = ProcessInfo::new(42);
        process.cmdline = vec![
            "tool".to_string(),
            "GITHUB_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789".to_string(),
        ];
        process.exe = "/home/u/.aws/credentials-helper".into();
        bundle.process_tree.push(process);
        bundle.descriptors.push(FdInfo::file(3, "/home/u/project/.env"));
        bundle.descriptors.push(FdInfo::file(4, "/home/u/project/src/main.rs"));
        bundle.runtime_diagnostics.push(RuntimeDiagnostic::new(
            "jvm",
            42,
            DiagnosticType::ThreadDump,
            "at Login.authenticate(password=hunter2)",
        ));
        bundle.levels.push(LevelRecord {
            level: DiagnosticLevel::L2,
            outcome: "failed: sample(1) saw api_key=abc123".to_string(),
            category: None,
            confidence: None,
            elapsed_ms: 1,
            budget_ms: 1,
        });

        redact_evidence_bundle(&mut bundle);
        let json = serde_json::to_string(&bundle).expect("serialize");
        for secret in [
            "ghp_abcdef",
            "hunter2",
            "abc123",
            "credentials-helper",
            "project/.env",
        ] {
            assert!(
                !json.contains(secret),
                "{secret} survived redaction: {json}"
            );
        }
        assert!(
            json.contains("src/main.rs"),
            "ordinary paths are kept: {json}"
        );
    }

    /// Socket endpoints are redacted like every other captured string: a
    /// Unix socket path that names a credential is withheld, one carrying a
    /// credential pattern is scrubbed, and Internet endpoints keep their
    /// address unless `[anti_halting.redaction] redact_private_ips` asks —
    /// then private addresses (IPv4, IPv4-mapped and IPv6 unique-local),
    /// and private addresses in free text, become `[PRIVATE_IP]` while
    /// public and loopback ones and the ports stay.
    #[test]
    fn test_redact_socket_endpoints_and_private_ips() {
        use crate::network::{AddressFamily, NetworkDiagnostics, Protocol, SocketInfo};
        use ah_proc_inspect::{FdInfo, FdType, SocketDomain, SocketInfo as FdSocketInfo};

        fn bundle() -> HangEvidenceBundle {
            let mut bundle =
                HangEvidenceBundle::new(7, Classification::new(BlockedCategory::Network, 0.9))
                    .with_command("curl http://10.1.2.3:8080/health");
            let socket = |local: &str, remote: Option<&str>| {
                let mut info = SocketInfo::new(AddressFamily::Inet, Protocol::Tcp);
                info.local = Some(local.to_string());
                info.remote = remote.map(str::to_string);
                info
            };
            bundle.network = Some(NetworkDiagnostics::new(vec![
                socket("192.168.1.20:51000", Some("10.0.0.5:5432")),
                socket("[::ffff:172.16.4.4]:443", Some("[fd12:3456::1]:9000")),
                socket("127.0.0.1:3000", Some("93.184.216.34:443")),
                socket("/run/user/1000/secrets/agent.sock", None),
                socket("/tmp/sock?token=abc123", None),
            ]));
            let mut fd = FdInfo::new(5, FdType::Socket);
            fd.socket_info = Some(FdSocketInfo {
                domain: SocketDomain::Inet,
                socket_type: ah_proc_inspect::SocketType::Stream,
                state: None,
                local_addr: Some("10.9.8.7:40000".to_string()),
                remote_addr: Some("8.8.8.8:53".to_string()),
            });
            bundle.descriptors.push(fd);
            bundle
        }

        // Default policy: credentials go, addresses stay.
        let mut kept = bundle();
        redact_evidence_bundle(&mut kept);
        let json = serde_json::to_string(&kept).expect("serialize");
        assert!(
            !json.contains("abc123"),
            "a credential in a socket path survived: {json}"
        );
        assert!(
            !json.contains("secrets/agent.sock"),
            "a credential-looking socket path survived: {json}"
        );
        for address in ["10.0.0.5:5432", "192.168.1.20:51000", "10.9.8.7:40000"] {
            assert!(
                json.contains(address),
                "private addresses are kept unless the policy redacts them ({address}): {json}"
            );
        }

        // redact_private_ips: private addresses go, everything else stays.
        let mut redacted = bundle();
        redact_evidence_bundle_with(
            &mut redacted,
            &RedactionPolicy::default().with_private_ips_redacted(true),
        );
        let json = serde_json::to_string(&redacted).expect("serialize");
        for address in [
            "10.0.0.5",
            "192.168.1.20",
            "172.16.4.4",
            "fd12:3456::1",
            "10.9.8.7",
            "10.1.2.3",
        ] {
            assert!(!json.contains(address), "{address} survived: {json}");
        }
        for kept in [
            "[PRIVATE_IP]:5432",
            "[PRIVATE_IP]:443",
            "[PRIVATE_IP]:9000",
            "[PRIVATE_IP]:40000",
            "127.0.0.1:3000",
            "93.184.216.34:443",
            "8.8.8.8:53",
            "http://[PRIVATE_IP]:8080/health",
        ] {
            assert!(json.contains(kept), "{kept} is expected in: {json}");
        }
    }

    #[test]
    fn test_compiled_patterns_valid() {
        // Ensure all patterns compile successfully
        assert!(
            !COMPILED_PATTERNS.is_empty(),
            "No patterns were compiled successfully"
        );
        assert_eq!(
            COMPILED_PATTERNS.len(),
            REDACTION_PATTERNS.len(),
            "Some patterns failed to compile"
        );
        assert_eq!(
            COMPILED_PRIVATE_IP_PATTERNS.len(),
            PRIVATE_IP_PATTERNS.len(),
            "Some private-address patterns failed to compile"
        );
    }
}
