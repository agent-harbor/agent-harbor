// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Tier-2 live-account registry (`test-accounts.toml`).
//!
//! This is the compile-time-embedded, single source of truth for which
//! dedicated per-provider live accounts the gated suite exercises and which
//! age-encrypted `secret_ref` basenames it expects on a trusted runner.
//!
//! Every account splits its references into two tiers (Credential-Automation
//! M15, `specs/Credential-Automation.md` §Testing Strategy):
//!
//! * [`TestAccount::soft_secret_refs`] — cached **soft** credentials that a
//!   warm-start path consumes as-is: long-lived issued tokens (`*-setup-token`),
//!   static keys (`*-api-key`, `*-xai-key`, `*-pat`), opt-in rotating lineages
//!   (`*-consumer-lineage`) and browser-session bundles (`*-browser-session`,
//!   `*-session`). The Tier-2a gate (`AH_LIVE_SOFT_CRED_TESTS=1`) decrypts and
//!   reads only these.
//! * [`TestAccount::hard_secret_refs`] — account-takeover **hard** credentials
//!   that only a full unattended login needs: first-factor passwords
//!   (`*-password`), TOTP seeds (`*-totp-seed`),
//!   soft passkeys (`*-soft-passkey`) and email magic-link channels
//!   (`*-email-channel`). Only the Tier-2b gate (`AH_LIVE_CRED_TESTS=1`) uses
//!   them.
//!
//! The tier of a reference is a property of its **name** ([`classify_secret_ref`]),
//! so a hard reference listed as soft (or an unknown reference) is rejected
//! when the registry is parsed rather than silently decrypted onto a soft-only
//! runner. A legacy, unsplit `secret_refs` list is still accepted and split by
//! the same classifier.

use serde::{Deserialize, Serialize};

/// The embedded contents of `test-accounts.toml` (crate-relative).
pub const EMBEDDED_TEST_ACCOUNTS_TOML: &str = include_str!("../test-accounts.toml");

/// The tier a secret reference belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SecretTier {
    /// A cached soft credential (Tier 2a).
    Soft,
    /// An account-takeover hard credential (Tier 2b only).
    Hard,
}

impl SecretTier {
    /// The CLI / log spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            SecretTier::Soft => "soft",
            SecretTier::Hard => "hard",
        }
    }
}

/// What a soft secret reference holds, which decides how the Tier-2a pipeline
/// seals and verifies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SoftSecretKind {
    /// A long-lived issued token (`claude setup-token`) — `CredentialKind::LongLivedIssuedToken`.
    LongLivedIssuedToken,
    /// A static API key / PAT — `CredentialKind::StaticKey`.
    StaticKey,
    /// A rotating OAuth lineage — `CredentialKind::RotatingToken`. Synced only
    /// on explicit opt-in (refresh-token reuse detection).
    RotatingToken,
    /// A Playwright `storageState` browser session — a `SessionBundle`.
    SessionBundle,
}

/// The soft kind a reference name denotes, if it names a soft credential.
pub fn soft_secret_kind(name: &str) -> Option<SoftSecretKind> {
    if name.ends_with("-setup-token") {
        Some(SoftSecretKind::LongLivedIssuedToken)
    } else if name.ends_with("-api-key") || name.ends_with("-xai-key") || name.ends_with("-pat") {
        Some(SoftSecretKind::StaticKey)
    } else if name.ends_with("-consumer-lineage") {
        Some(SoftSecretKind::RotatingToken)
    } else if name.ends_with("-session") {
        // Covers `*-browser-session` and the older `gemini-session` spelling.
        Some(SoftSecretKind::SessionBundle)
    } else {
        None
    }
}

/// True iff a reference name denotes an account-takeover hard credential.
fn is_hard_secret_name(name: &str) -> bool {
    name.ends_with("-password")
        || name.ends_with("-totp-seed")
        || name.ends_with("-soft-passkey")
        || name.ends_with("-email-channel")
}

/// The tier a reference name belongs to; `None` for an unknown shape.
pub fn classify_secret_ref(name: &str) -> Option<SecretTier> {
    if is_hard_secret_name(name) {
        Some(SecretTier::Hard)
    } else if soft_secret_kind(name).is_some() {
        Some(SecretTier::Soft)
    } else {
        None
    }
}

/// A single dedicated live account for the gated Tier-2 suite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawTestAccount")]
pub struct TestAccount {
    /// Stable account id (e.g. `claude`, `codex`).
    pub id: String,
    /// The upstream provider (e.g. `anthropic`, `openai`).
    pub provider: String,
    /// The mock login-page class that reproduces this provider's shape
    /// (`password` | `totp` | `webauthn` | `oauth` | `email`).
    pub login_class: String,
    /// Cached soft-credential secret basenames (`.age` suffix dropped).
    pub soft_secret_refs: Vec<String>,
    /// Hard-credential secret basenames (`.age` suffix dropped).
    pub hard_secret_refs: Vec<String>,
}

impl TestAccount {
    /// Every secret reference of the account, soft first, in declaration order.
    /// The Tier-2b gate requires all of them.
    pub fn secret_refs(&self) -> Vec<String> {
        self.soft_secret_refs.iter().chain(&self.hard_secret_refs).cloned().collect()
    }

    /// The references of one tier.
    pub fn refs_of(&self, tier: SecretTier) -> &[String] {
        match tier {
            SecretTier::Soft => &self.soft_secret_refs,
            SecretTier::Hard => &self.hard_secret_refs,
        }
    }

    /// The soft references Tier 2a may use: every soft reference except the
    /// rotating lineages, which need the explicit `include_rotating` opt-in
    /// (concurrent use of one refresh-token family can revoke it — RFC 9700
    /// §4.14.2 refresh-token reuse detection).
    pub fn eligible_soft_refs(&self, include_rotating: bool) -> Vec<String> {
        self.soft_secret_refs
            .iter()
            .filter(|r| {
                include_rotating || soft_secret_kind(r) != Some(SoftSecretKind::RotatingToken)
            })
            .cloned()
            .collect()
    }
}

/// The on-disk shape of an account, before tier validation.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTestAccount {
    id: String,
    provider: String,
    login_class: String,
    #[serde(default)]
    soft_secret_refs: Vec<String>,
    #[serde(default)]
    hard_secret_refs: Vec<String>,
    /// Legacy unsplit list (pre-Tier-2a), split by [`classify_secret_ref`].
    #[serde(default)]
    secret_refs: Vec<String>,
}

/// Why a registry account was rejected (surfaced as the TOML parse error).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryError(String);

impl std::fmt::Display for RegistryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RegistryError {}

impl TryFrom<RawTestAccount> for TestAccount {
    type Error = RegistryError;

    fn try_from(raw: RawTestAccount) -> Result<Self, Self::Error> {
        let mut soft = Vec::new();
        let mut hard = Vec::new();
        let push = |list: &mut Vec<String>, name: &str| {
            if !list.iter().any(|r| r == name) {
                list.push(name.to_string());
            }
        };
        for name in &raw.soft_secret_refs {
            match classify_secret_ref(name) {
                Some(SecretTier::Soft) => push(&mut soft, name),
                Some(SecretTier::Hard) => {
                    return Err(RegistryError(format!(
                        "account {}: `{name}` is a hard credential and must be listed in \
                         hard_secret_refs, never soft_secret_refs",
                        raw.id
                    )));
                }
                None => {
                    return Err(RegistryError(format!(
                        "account {}: soft secret ref `{name}` has no known soft-credential shape",
                        raw.id
                    )));
                }
            }
        }
        for name in &raw.hard_secret_refs {
            match classify_secret_ref(name) {
                Some(SecretTier::Hard) => push(&mut hard, name),
                _ => {
                    return Err(RegistryError(format!(
                        "account {}: hard secret ref `{name}` is not a hard-credential shape \
                         (*-password, *-totp-seed, *-soft-passkey, *-email-channel)",
                        raw.id
                    )));
                }
            }
        }
        for name in &raw.secret_refs {
            match classify_secret_ref(name) {
                Some(SecretTier::Soft) => push(&mut soft, name),
                Some(SecretTier::Hard) => push(&mut hard, name),
                None => {
                    return Err(RegistryError(format!(
                        "account {}: legacy secret ref `{name}` cannot be classified soft or hard",
                        raw.id
                    )));
                }
            }
        }
        Ok(Self {
            id: raw.id,
            provider: raw.provider,
            login_class: raw.login_class,
            soft_secret_refs: soft,
            hard_secret_refs: hard,
        })
    }
}

/// The parsed `test-accounts.toml` registry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TestAccountsRegistry {
    #[serde(default, rename = "accounts")]
    pub accounts: Vec<TestAccount>,
}

impl TestAccountsRegistry {
    /// Parse a registry from TOML text. Fails on a misclassified or unknown
    /// secret reference (see the module docs).
    pub fn from_toml_str(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    /// The registry embedded at compile time from `test-accounts.toml`.
    pub fn embedded() -> Self {
        Self::from_toml_str(EMBEDDED_TEST_ACCOUNTS_TOML)
            .expect("embedded test-accounts.toml must parse")
    }

    /// Every distinct `secret_ref` across all accounts (both tiers), in
    /// declaration order.
    pub fn all_secret_refs(&self) -> Vec<String> {
        dedup(self.accounts.iter().flat_map(TestAccount::secret_refs))
    }

    /// Every distinct reference of one tier, in declaration order.
    pub fn secret_refs_of(&self, tier: SecretTier) -> Vec<String> {
        dedup(self.accounts.iter().flat_map(|a| a.refs_of(tier).iter().cloned()))
    }

    /// Every distinct soft reference Tier 2a may use (see
    /// [`TestAccount::eligible_soft_refs`]), in declaration order.
    pub fn eligible_soft_secret_refs(&self, include_rotating: bool) -> Vec<String> {
        dedup(self.accounts.iter().flat_map(|a| a.eligible_soft_refs(include_rotating)))
    }

    /// The account ids, in declaration order.
    pub fn account_ids(&self) -> Vec<String> {
        self.accounts.iter().map(|a| a.id.clone()).collect()
    }
}

fn dedup(refs: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for r in refs {
        if !seen.contains(&r) {
            seen.push(r);
        }
    }
    seen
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
        // The infra cred-live roster these names must mirror is not provisioned
        // yet (issues/2026-10-22-the-cred-live-workflow-depends-on-an-unprovisioned-infra-decrypt-helper.org).
        let soft = reg.secret_refs_of(SecretTier::Soft);
        for expected in [
            "claude-setup-token",
            "claude-browser-session",
            "codex-consumer-lineage",
            "chatgpt-browser-session",
            "cursor-api-key",
            "cursor-browser-session",
            "copilot-pat",
            "grok-xai-key",
            "grok-browser-session",
            "gemini-session",
        ] {
            assert!(
                soft.contains(&expected.to_string()),
                "missing soft secret_ref {expected}"
            );
        }
        let hard = reg.secret_refs_of(SecretTier::Hard);
        for expected in [
            "claude-email-channel",
            "codex-password",
            "cursor-password",
            "copilot-password",
            "grok-password",
            "codex-totp-seed",
            "cursor-totp-seed",
            "grok-totp-seed",
        ] {
            assert!(
                hard.contains(&expected.to_string()),
                "missing hard secret_ref {expected}"
            );
        }
        // The tiers are disjoint, and the union is what Tier 2b requires.
        assert!(soft.iter().all(|r| !hard.contains(r)));
        assert_eq!(reg.all_secret_refs().len(), soft.len() + hard.len());
    }

    #[test]
    fn every_embedded_ref_is_in_the_tier_its_name_denotes() {
        let reg = TestAccountsRegistry::embedded();
        for acct in &reg.accounts {
            for r in &acct.soft_secret_refs {
                assert_eq!(classify_secret_ref(r), Some(SecretTier::Soft), "{r}");
            }
            for r in &acct.hard_secret_refs {
                assert_eq!(classify_secret_ref(r), Some(SecretTier::Hard), "{r}");
            }
        }
    }

    #[test]
    fn classifier_maps_reference_shapes() {
        use SoftSecretKind::*;
        assert_eq!(
            soft_secret_kind("claude-setup-token"),
            Some(LongLivedIssuedToken)
        );
        assert_eq!(soft_secret_kind("cursor-api-key"), Some(StaticKey));
        assert_eq!(soft_secret_kind("grok-xai-key"), Some(StaticKey));
        assert_eq!(soft_secret_kind("copilot-pat"), Some(StaticKey));
        assert_eq!(
            soft_secret_kind("codex-consumer-lineage"),
            Some(RotatingToken)
        );
        assert_eq!(
            soft_secret_kind("claude-browser-session"),
            Some(SessionBundle)
        );
        assert_eq!(soft_secret_kind("gemini-session"), Some(SessionBundle));
        for hard in [
            "claude-totp-seed",
            "x-soft-passkey",
            "claude-email-channel",
            "codex-password",
        ] {
            assert_eq!(classify_secret_ref(hard), Some(SecretTier::Hard), "{hard}");
            assert_eq!(soft_secret_kind(hard), None, "{hard}");
        }
        assert_eq!(classify_secret_ref("mystery-blob"), None);
    }

    #[test]
    fn hard_ref_listed_as_soft_is_rejected() {
        let toml = r#"
            [[accounts]]
            id = "fixture"
            provider = "example"
            login_class = "password"
            soft_secret_refs = ["fixture-totp-seed"]
        "#;
        let err = TestAccountsRegistry::from_toml_str(toml).expect_err("must reject");
        assert!(err.to_string().contains("hard credential"), "{err}");
    }

    #[test]
    fn soft_ref_listed_as_hard_and_unknown_refs_are_rejected() {
        let as_hard = r#"
            [[accounts]]
            id = "fixture"
            provider = "example"
            login_class = "password"
            hard_secret_refs = ["fixture-setup-token"]
        "#;
        assert!(TestAccountsRegistry::from_toml_str(as_hard).is_err());
        let unknown = r#"
            [[accounts]]
            id = "fixture"
            provider = "example"
            login_class = "password"
            soft_secret_refs = ["fixture-mystery"]
        "#;
        assert!(TestAccountsRegistry::from_toml_str(unknown).is_err());
    }

    #[test]
    fn legacy_unsplit_secret_refs_are_split_by_name() {
        let toml = r#"
            [[accounts]]
            id = "fixture"
            provider = "example"
            login_class = "password"
            secret_refs = ["fixture-api-key", "fixture-totp-seed", "fixture-browser-session"]
        "#;
        let reg = TestAccountsRegistry::from_toml_str(toml).expect("legacy parses");
        let acct = &reg.accounts[0];
        assert_eq!(
            acct.soft_secret_refs,
            vec!["fixture-api-key", "fixture-browser-session"]
        );
        assert_eq!(acct.hard_secret_refs, vec!["fixture-totp-seed"]);
        assert_eq!(
            acct.secret_refs(),
            vec![
                "fixture-api-key",
                "fixture-browser-session",
                "fixture-totp-seed"
            ]
        );
    }
}
