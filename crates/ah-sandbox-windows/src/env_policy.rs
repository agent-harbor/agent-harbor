// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Environment allowlisting for the Windows sandbox child process.
//!
//! SECURITY: the sandboxed agent is untrusted. The Linux sandbox path
//! `--clearenv`s the child and re-seeds only an explicit set of variables,
//! so supervisor secrets (API keys, cloud credentials, tokens that happen
//! to live in the parent environment) never reach the agent. The Windows
//! path historically started the child environment from
//! `std::env::vars()` — the FULL parent environment — which leaks every
//! such secret into untrusted code.
//!
//! This module mirrors the Linux clear-then-allowlist behaviour: the child
//! env is built from
//!
//!   * a small set of OS-essential variables (without which many Windows
//!     processes fail to start at all), copied from the parent only if
//!     present;
//!   * every `AH_SANDBOX_*` control variable from the parent (these are
//!     how the sandbox communicates policy to the injected shim); and
//!   * the caller-supplied `extra_vars` (which always win on conflict).
//!
//! Everything else from the parent environment is dropped.
//!
//! The core [`build_child_env`] function is intentionally pure and
//! platform-independent (it takes the parent environment as an iterator)
//! so it can be unit-tested on any host, not just Windows.

/// OS-essential variables copied from the parent environment when present.
///
/// These are required for basic process startup / DLL resolution on Windows
/// and carry no secret material. The match is case-insensitive (Windows env
/// var names are case-insensitive).
const ESSENTIAL_VARS: &[&str] = &[
    "SystemRoot",
    "SystemDrive",
    "windir",
    "PATH",
    "PATHEXT",
    "COMSPEC",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "TEMP",
    "TMP",
    // Standard user/profile dirs many tools require to function. These are
    // directory paths, not secrets.
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "APPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "COMMONPROGRAMFILES",
];

/// Build the sandboxed child's environment from an explicit allowlist.
///
/// `parent` yields the parent process's `(key, value)` pairs. `extra_vars`
/// are the caller's required variables and always override anything pulled
/// from the parent.
///
/// The result is sorted case-insensitively by key (the Windows environment
/// block convention) and contains no duplicate keys.
pub fn build_child_env<I>(parent: I, extra_vars: &[(String, String)]) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut out: Vec<(String, String)> = Vec::new();

    let is_allowlisted = |key: &str| -> bool {
        // AH_SANDBOX_* control variables always pass.
        if key.len() >= 11 && key[..11].eq_ignore_ascii_case("AH_SANDBOX_") {
            return true;
        }
        ESSENTIAL_VARS.iter().any(|e| e.eq_ignore_ascii_case(key))
    };

    for (key, value) in parent {
        if is_allowlisted(&key) {
            // De-dup case-insensitively, keeping the first occurrence.
            if !out.iter().any(|(k, _)| k.eq_ignore_ascii_case(&key)) {
                out.push((key, value));
            }
        }
    }

    // Apply caller overrides (they win on conflict).
    for (key, value) in extra_vars {
        out.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
        out.push((key.clone(), value.clone()));
    }

    out.sort_by(|(a, _), (b, _)| a.to_ascii_uppercase().cmp(&b.to_ascii_uppercase()));
    out
}

/// Convenience wrapper that sources the parent environment from the current
/// process (`std::env::vars()`).
pub fn build_child_env_from_current(extra_vars: &[(String, String)]) -> Vec<(String, String)> {
    build_child_env(std::env::vars(), extra_vars)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parent() -> Vec<(String, String)> {
        vec![
            // Secrets / arbitrary parent vars that MUST be dropped.
            ("AWS_SECRET_ACCESS_KEY".to_string(), "topsecret".to_string()),
            ("OPENAI_API_KEY".to_string(), "sk-leak".to_string()),
            ("GITHUB_TOKEN".to_string(), "ghp_leak".to_string()),
            ("RANDOM_SUPERVISOR_VAR".to_string(), "nope".to_string()),
            // Essential var that should survive.
            ("SystemRoot".to_string(), "C:\\Windows".to_string()),
            // AH_SANDBOX_* control var that should survive.
            ("AH_SANDBOX_SESSION_ID".to_string(), "sess-123".to_string()),
        ]
    }

    #[test]
    fn drops_non_allowlisted_parent_secrets() {
        let env = build_child_env(parent(), &[]);
        let has = |k: &str| env.iter().any(|(key, _)| key.eq_ignore_ascii_case(k));
        assert!(!has("AWS_SECRET_ACCESS_KEY"), "secret must be dropped");
        assert!(!has("OPENAI_API_KEY"), "secret must be dropped");
        assert!(!has("GITHUB_TOKEN"), "secret must be dropped");
        assert!(
            !has("RANDOM_SUPERVISOR_VAR"),
            "arbitrary var must be dropped"
        );
    }

    #[test]
    fn keeps_essential_and_ah_sandbox_vars() {
        let env = build_child_env(parent(), &[]);
        let get = |k: &str| {
            env.iter().find(|(key, _)| key.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone())
        };
        assert_eq!(get("SystemRoot").as_deref(), Some("C:\\Windows"));
        assert_eq!(get("AH_SANDBOX_SESSION_ID").as_deref(), Some("sess-123"));
    }

    #[test]
    fn extra_vars_override_and_are_included() {
        let extra = vec![
            (
                "AH_SANDBOX_NET_POLICY".to_string(),
                "loopback_only".to_string(),
            ),
            // Override an essential var.
            ("SystemRoot".to_string(), "D:\\Win".to_string()),
        ];
        let env = build_child_env(parent(), &extra);
        let get = |k: &str| {
            env.iter().find(|(key, _)| key.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone())
        };
        assert_eq!(
            get("AH_SANDBOX_NET_POLICY").as_deref(),
            Some("loopback_only")
        );
        assert_eq!(get("SystemRoot").as_deref(), Some("D:\\Win"));
        // No duplicate SystemRoot entries.
        let count = env.iter().filter(|(k, _)| k.eq_ignore_ascii_case("SystemRoot")).count();
        assert_eq!(count, 1, "override must not duplicate the key");
    }

    #[test]
    fn output_is_sorted_case_insensitively() {
        let env = build_child_env(parent(), &[]);
        let mut prev: Option<String> = None;
        for (k, _) in &env {
            let up = k.to_ascii_uppercase();
            if let Some(p) = prev {
                assert!(p <= up, "env block must be sorted: {p} > {up}");
            }
            prev = Some(up);
        }
    }
}
