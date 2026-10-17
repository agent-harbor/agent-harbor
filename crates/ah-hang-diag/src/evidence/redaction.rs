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

use super::bundle::{HangEvidenceBundle, OutputSample};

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
    (r"(https?://)[^:]+:[^@]+@", "$1[CREDENTIALS]@"),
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
    // Redact command
    if let Some(ref command) = bundle.command {
        bundle.command = Some(redact_string(command));
    }

    // Redact output sample
    if let Some(ref mut output) = bundle.output_sample {
        redact_output_sample(output);
    }

    // Redact classification evidence
    for evidence in &mut bundle.classification.evidence {
        *evidence = redact_string(evidence);
    }

    // Redact thread details
    for thread in &mut bundle.classification.threads {
        if let Some(ref details) = thread.details {
            thread.details = Some(redact_string(details));
        }
    }

    // Redact degradation reasons (they might contain paths or other sensitive info)
    for reason in &mut bundle.degradation_reasons {
        *reason = redact_string(reason);
    }

    // The process tree: arguments are where secrets are passed on a command
    // line, and executable paths can name credential files.
    for process in &mut bundle.process_tree {
        process.cmdline = redact_args(&process.cmdline);
        let exe = process.exe.to_string_lossy().into_owned();
        if looks_like_secret_path(&exe) {
            process.exe = SENSITIVE_PATH_REDACTED.into();
        }
    }

    // Descriptor paths: a credential file the command has open is named but
    // not revealed.
    for fd in &mut bundle.descriptors {
        if let Some(path) = &fd.path {
            fd.path = Some(if looks_like_secret_path(path) {
                SENSITIVE_PATH_REDACTED.to_string()
            } else {
                redact_string(path)
            });
        }
    }

    // Runtime dumps quote program state, which can include credentials.
    for diagnostic in &mut bundle.runtime_diagnostics {
        diagnostic.content = redact_string(&diagnostic.content);
    }

    // Level outcomes carry error text, which can quote paths and arguments.
    for level in &mut bundle.levels {
        level.outcome = redact_string(&level.outcome);
    }

    // Stack frames are symbol names; a symbol never carries a credential,
    // but the thread labels next to them are free text.
    if let Some(stacks) = &mut bundle.stacks {
        for thread in &mut stacks.threads {
            for frame in &mut thread.top_frames {
                *frame = redact_string(frame);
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
        redacted.push(redact_string(arg));
    }
    redacted
}

/// Redacts sensitive information from an output sample in place.
fn redact_output_sample(sample: &mut OutputSample) {
    for line in &mut sample.head {
        *line = redact_string(line);
    }
    for line in &mut sample.tail {
        *line = redact_string(line);
    }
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
    }
}
