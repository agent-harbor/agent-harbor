// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Tier-2 live-account registry (`test-accounts.toml`).
//!
//! This is the compile-time-embedded, single source of truth for which
//! dedicated per-provider live accounts the gated suite exercises and which
//! age-encrypted `secret_ref` basenames it expects on a trusted runner.

use serde::{Deserialize, Serialize};

/// The embedded contents of `test-accounts.toml` (crate-relative).
pub const EMBEDDED_TEST_ACCOUNTS_TOML: &str = include_str!("../test-accounts.toml");

/// A single dedicated live account for the gated Tier-2 suite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestAccount {
    /// Stable account id (e.g. `claude`, `codex`).
    pub id: String,
    /// The upstream provider (e.g. `anthropic`, `openai`).
    pub provider: String,
    /// The mock login-page class that reproduces this provider's shape
    /// (`password` | `totp` | `webauthn` | `oauth` | `email`).
    pub login_class: String,
    /// The age-encrypted secret basenames (`.age` suffix dropped) this account
    /// requires to be present (decrypted) for the live suite to run it.
    #[serde(default)]
    pub secret_refs: Vec<String>,
}

/// The parsed `test-accounts.toml` registry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TestAccountsRegistry {
    #[serde(default, rename = "accounts")]
    pub accounts: Vec<TestAccount>,
}

impl TestAccountsRegistry {
    /// Parse a registry from TOML text.
    pub fn from_toml_str(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    /// The registry embedded at compile time from `test-accounts.toml`.
    pub fn embedded() -> Self {
        Self::from_toml_str(EMBEDDED_TEST_ACCOUNTS_TOML)
            .expect("embedded test-accounts.toml must parse")
    }

    /// Every distinct `secret_ref` across all accounts, in declaration order.
    pub fn all_secret_refs(&self) -> Vec<String> {
        let mut seen = Vec::new();
        for acct in &self.accounts {
            for r in &acct.secret_refs {
                if !seen.contains(r) {
                    seen.push(r.clone());
                }
            }
        }
        seen
    }

    /// The account ids, in declaration order.
    pub fn account_ids(&self) -> Vec<String> {
        self.accounts.iter().map(|a| a.id.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_registry_parses_and_covers_expected_accounts() {
        let reg = TestAccountsRegistry::embedded();
        let ids = reg.account_ids();
        for expected in ["claude", "codex", "cursor", "copilot", "grok", "gemini"] {
            assert!(
                ids.contains(&expected.to_string()),
                "missing account {expected}"
            );
        }
        // Mirrors the infra `names` default in modules/cred-live/default.nix.
        let refs = reg.all_secret_refs();
        for expected in [
            "claude-setup-token",
            "claude-totp-seed",
            "codex-consumer-lineage",
            "codex-totp-seed",
            "cursor-api-key",
            "cursor-totp-seed",
            "cursor-browser-session",
            "copilot-pat",
            "grok-xai-key",
            "grok-totp-seed",
            "gemini-session",
        ] {
            assert!(
                refs.contains(&expected.to_string()),
                "missing secret_ref {expected}"
            );
        }
    }
}
