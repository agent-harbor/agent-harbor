// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

pub(crate) const REDACTED_VALUE: &str = "[REDACTED]";

pub(crate) fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first == '_' || first.is_ascii_alphabetic()) {
        return false;
    }
    chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

pub(crate) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub(crate) fn shell_env_assignment(key: &str, value: &str) -> String {
    format!("{key}={}", shell_quote(value))
}

pub(crate) fn redacted_shell_env_assignment(key: &str, value: &str) -> String {
    let value = if is_sensitive_env_value(key, value) {
        REDACTED_VALUE.to_string()
    } else {
        value.to_string()
    };
    shell_env_assignment(key, &value)
}

pub(crate) fn command_summary_for_diagnostics(cmd: &[&str]) -> String {
    match cmd.split_first() {
        Some((program, args)) => format!("{program} ({} arg(s))", args.len()),
        None => "(empty command)".to_string(),
    }
}

pub(crate) fn is_sensitive_env_value(key: &str, value: &str) -> bool {
    is_sensitive_env_key(key) || looks_like_secret(value)
}

fn is_sensitive_env_key(key: &str) -> bool {
    let mut normalized = String::with_capacity(key.len());
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() {
            normalized.push(ch.to_ascii_lowercase());
        }
    }

    normalized.contains("secret")
        || normalized.contains("token")
        || normalized.contains("password")
        || normalized.contains("passwd")
        || normalized.contains("credential")
        || normalized.contains("apikey")
        || normalized.contains("authorization")
        || normalized.ends_with("privatekey")
        || normalized.ends_with("accesskey")
}

fn looks_like_secret(value: &str) -> bool {
    let value = value.trim();
    value.starts_with("sk-")
        || value.starts_with("sk_")
        || value.starts_with("sk_live_")
        || value.starts_with("sk-proj-")
        || value.starts_with("xoxb-")
        || value.starts_with("xoxp-")
        || value.starts_with("ghp_")
        || value.starts_with("gho_")
        || value.starts_with("github_pat_")
        || value.starts_with("glpat-")
        || (value.starts_with("eyJ") && value.matches('.').count() >= 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_posix_env_names() {
        for name in ["AH_LOG_LEVEL", "_AH_TOKEN", "OPENAI_API_KEY", "A1"] {
            assert!(is_valid_env_name(name), "{name} should be valid");
        }

        for name in ["", "1TOKEN", "OPENAI_API_KEY; echo pwned", "BAD-NAME"] {
            assert!(!is_valid_env_name(name), "{name:?} should be invalid");
        }
    }

    #[test]
    fn redacts_sensitive_env_assignments_for_diagnostics() {
        let api_key = "sk-proj-review-secret-1234567890";
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.signature";

        let redacted_key = redacted_shell_env_assignment("OPENAI_API_KEY", api_key);
        let redacted_jwt = redacted_shell_env_assignment("CUSTOM_VALUE", jwt);
        let benign = redacted_shell_env_assignment("AH_LOG_LEVEL", "debug");

        assert!(redacted_key.contains(REDACTED_VALUE));
        assert!(!redacted_key.contains(api_key));
        assert!(redacted_jwt.contains(REDACTED_VALUE));
        assert!(!redacted_jwt.contains(jwt));
        assert_eq!(benign, "AH_LOG_LEVEL='debug'");
    }

    #[test]
    fn command_summary_omits_secret_bearing_args() {
        let secret = "OPENAI_API_KEY='sk-proj-review-secret-1234567890' ah webui";
        let summary = command_summary_for_diagnostics(&["sh", "-c", secret]);

        assert_eq!(summary, "sh (2 arg(s))");
        assert!(!summary.contains("sk-proj-review-secret"));
        assert!(!summary.contains("OPENAI_API_KEY"));
    }
}
