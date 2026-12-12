// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The portable form of a session's repository LLM policy, as a remote-mode
//! capture session carries it to the remote LLM proxy host
//! (`specs/Remote-LLM-Proxy-Account-Selection.md` § The portable policy,
//! decisions Q35-Q36; `RAR-AREQ1`-`RAR-AREQ3`, `RLP-AREQ6`).
//!
//! A device resolves its effective policy against **its own** accounts
//! ([`crate::config::EffectiveRepoLlmPolicy`]). In remote mode the accounts
//! that matter are the proxy host's, so the device sends the policy **before**
//! that evaluation: per governed repository, its intersected allowed providers
//! and one account-token set per constraint that applies to it (its own
//! `[repo.llm-policy] allowed-accounts`, each matched trusted routing rule's
//! `allowed-accounts`), plus the matched rules' `preferred-accounts` tokens.
//! The proxy host evaluates it with [`PortableRepoLlmPolicy::evaluate`], which
//! runs the local resolver's final phase
//! ([`crate::config::effective_policy_from_resolutions`]) over its own
//! accounts, so both sides decide "is this account permitted" identically.
//!
//! The tokens are the user's own account labels from trusted configuration,
//! resolved on the device; a repository still never carries a personal label
//! (`RAR-AREQ2`). The policy only ever narrows what the device's token could
//! select anyway (decision Q36), so the proxy honours it without further
//! proof.

use serde::{Deserialize, Serialize};

use crate::config::{
    DefaultUnmatchedPolicy, DisjointRepoPolicyError, EffectiveRepoLlmPolicy, RepoConstraintOrigin,
    RepoPolicyResolution, effective_policy_from_resolutions,
};
use crate::routing::{ConfiguredAccount, RepoMatchSubject};
use ah_config_types::policy_floor::SecurityCriticalKey;

/// The id of the constraint that carries a continuation's persisted
/// allow-lists (`RAR4`), so a resumed or forked session never widens.
pub const PERSISTED_SESSION_POLICY_ID: &str = "persisted-session-policy";

/// The scope tag the proxy host records as the origin of a portable
/// constraint (provenance in a `disjoint-repository-llm-policy` diagnostic).
pub const REMOTE_DEVICE_SCOPE: &str = "remote-device";

/// Most constraints one portable policy may carry.
pub const MAX_CONSTRAINTS: usize = 256;
/// Most account-token sets one constraint may carry.
pub const MAX_ACCOUNT_SETS: usize = 64;
/// Most tokens one list (a provider list, an account set, the preferred
/// tokens) may carry.
pub const MAX_TOKENS: usize = 256;
/// Longest accepted id or token, in bytes.
pub const MAX_TOKEN_BYTES: usize = 256;

/// One governed repository's constraints (or the persisted session
/// allow-lists, [`PERSISTED_SESSION_POLICY_ID`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableRepoConstraint {
    /// The governed repository's id.
    pub id: String,
    /// Its intersected `allowed-providers`; `None` is unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_providers: Option<Vec<String>>,
    /// One token set per account constraint that applies to it. An account is
    /// permitted when it matches a token of **every** set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_sets: Vec<Vec<String>>,
}

impl PortableRepoConstraint {
    /// Whether this constraint restricts anything.
    pub fn restricts(&self) -> bool {
        self.allowed_providers.is_some() || !self.account_sets.is_empty()
    }

    /// Whether `account` satisfies this constraint: its provider is allowed
    /// and it matches a token of every account set.
    pub fn permits(&self, account: &ConfiguredAccount) -> bool {
        account.provider_allowed(self.allowed_providers.as_deref())
            && self
                .account_sets
                .iter()
                .all(|tokens| tokens.iter().any(|token| account.matches_token(token)))
    }

    /// This constraint as the resolver's per-repository resolution, with its
    /// permitted accounts computed against `configured`.
    fn resolution(&self, configured: &[ConfiguredAccount]) -> RepoPolicyResolution {
        let scopes = vec![REMOTE_DEVICE_SCOPE.to_string()];
        let mut origins = Vec::new();
        if let Some(providers) = &self.allowed_providers {
            origins.push(RepoConstraintOrigin::InlinePolicy {
                key: SecurityCriticalKey::RepoLlmPolicyAllowedProviders.dotted().to_string(),
                scopes: scopes.clone(),
                values: providers.clone(),
            });
        }
        for set in &self.account_sets {
            origins.push(RepoConstraintOrigin::InlinePolicy {
                key: SecurityCriticalKey::RepoLlmPolicyAllowedAccounts.dotted().to_string(),
                scopes: scopes.clone(),
                values: set.clone(),
            });
        }
        RepoPolicyResolution {
            repository: self.id.clone(),
            subject: RepoMatchSubject {
                repo_id: self.id.clone(),
                ..RepoMatchSubject::default()
            },
            allowed_providers: self.allowed_providers.clone(),
            allowed_accounts: None,
            permitted_accounts: configured
                .iter()
                .filter(|account| self.permits(account))
                .map(ConfiguredAccount::qualified)
                .collect(),
            origins,
            // The device already applied `default-unmatched-policy = "deny"`.
            matched_trusted_policy: true,
            ignored_untrusted_attributes: Vec::new(),
            rejected_widenings: Vec::new(),
            preferred_accounts: Vec::new(),
        }
    }
}

/// A session's effective repository LLM policy, before it is evaluated
/// against any account list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableRepoLlmPolicy {
    /// One entry per governed repository ($\text{GovernedRepos}(S)$), plus the
    /// persisted session allow-lists when the session has them.
    pub repositories: Vec<PortableRepoConstraint>,
    /// The matched rules' `preferred-accounts` tokens, in rank order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preferred_accounts: Vec<String>,
}

impl PortableRepoLlmPolicy {
    /// The portable form of the per-repository resolutions a device's
    /// resolver computed (from a successful resolution, or from the
    /// `NoPermittedAccount` diagnosis of a device that has no permitted
    /// account of its own).
    pub fn from_resolutions(repositories: &[RepoPolicyResolution]) -> Self {
        let mut preferred_accounts: Vec<String> = Vec::new();
        let constraints = repositories
            .iter()
            .map(|repo| {
                for token in &repo.preferred_accounts {
                    if !preferred_accounts.contains(token) {
                        preferred_accounts.push(token.clone());
                    }
                }
                let account_sets = repo
                    .origins
                    .iter()
                    .filter_map(|origin| match origin {
                        RepoConstraintOrigin::InlinePolicy { key, values, .. }
                            if key
                                == SecurityCriticalKey::RepoLlmPolicyAllowedAccounts.dotted() =>
                        {
                            Some(values.clone())
                        }
                        RepoConstraintOrigin::RoutingRule {
                            allowed_accounts, ..
                        } => allowed_accounts.clone(),
                        RepoConstraintOrigin::InlinePolicy { .. } => None,
                    })
                    .collect();
                PortableRepoConstraint {
                    id: repo.repository.clone(),
                    allowed_providers: repo.allowed_providers.clone(),
                    account_sets,
                }
            })
            .collect();
        Self {
            repositories: constraints,
            preferred_accounts,
        }
    }

    /// Add a continuation's persisted allow-lists (`RAR4`) as one more
    /// constraint, when it has any.
    pub fn with_persisted_allow_lists(
        mut self,
        providers: Option<&[String]>,
        accounts: Option<&[String]>,
    ) -> Self {
        if providers.is_none() && accounts.is_none() {
            return self;
        }
        self.repositories.push(PortableRepoConstraint {
            id: PERSISTED_SESSION_POLICY_ID.to_string(),
            allowed_providers: providers.map(<[String]>::to_vec),
            account_sets: accounts.map(|accounts| vec![accounts.to_vec()]).unwrap_or_default(),
        });
        self
    }

    /// Whether any constraint restricts providers or accounts. A policy that
    /// restricts nothing is no policy: every account is permitted.
    pub fn restricts(&self) -> bool {
        self.repositories.iter().any(PortableRepoConstraint::restricts)
    }

    /// Check the bounds a proxy host accepts ([`MAX_CONSTRAINTS`],
    /// [`MAX_ACCOUNT_SETS`], [`MAX_TOKENS`], [`MAX_TOKEN_BYTES`]) and that
    /// every id and token is non-empty printable text.
    pub fn validate(&self) -> Result<(), &'static str> {
        fn token_ok(token: &str) -> bool {
            !token.trim().is_empty()
                && token.len() <= MAX_TOKEN_BYTES
                && !token.chars().any(char::is_control)
        }
        fn list_ok(list: &[String]) -> bool {
            list.len() <= MAX_TOKENS && list.iter().all(|token| token_ok(token))
        }
        if self.repositories.len() > MAX_CONSTRAINTS {
            return Err("llm_policy has too many repositories");
        }
        if !list_ok(&self.preferred_accounts) {
            return Err("llm_policy preferred_accounts is invalid");
        }
        for constraint in &self.repositories {
            if !token_ok(&constraint.id) {
                return Err("llm_policy repository id is invalid");
            }
            if constraint.allowed_providers.as_deref().is_some_and(|list| !list_ok(list)) {
                return Err("llm_policy allowed_providers is invalid");
            }
            if constraint.account_sets.len() > MAX_ACCOUNT_SETS
                || !constraint.account_sets.iter().all(|set| list_ok(set))
            {
                return Err("llm_policy account_sets is invalid");
            }
        }
        Ok(())
    }

    /// Evaluate the policy against `configured` (the proxy host's accounts):
    /// the effective policy over them, or the fail-closed diagnosis
    /// (`disjoint-repository-llm-policy`) when the providers do not intersect
    /// or no account satisfies every constraint.
    pub fn evaluate(
        &self,
        configured: &[ConfiguredAccount],
    ) -> Result<EffectiveRepoLlmPolicy, DisjointRepoPolicyError> {
        // Q82 rule 5: the proxy host's accounts answer to every name of the
        // merged account they are part of, as a local launch's do.
        let configured = &crate::routing::resolve_merged_accounts(configured);
        let normalized: Vec<PortableRepoConstraint> = self
            .repositories
            .iter()
            .map(|constraint| PortableRepoConstraint {
                allowed_providers: constraint.allowed_providers.as_ref().map(|providers| {
                    providers.iter().map(|p| p.trim().to_ascii_lowercase()).collect()
                }),
                ..constraint.clone()
            })
            .collect();
        effective_policy_from_resolutions(
            normalized.iter().map(|constraint| constraint.id.clone()).collect(),
            normalized.iter().map(|constraint| constraint.resolution(configured)).collect(),
            self.preferred_accounts.clone(),
            configured,
            DefaultUnmatchedPolicy::Allow,
            Vec::new(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DisjointRepoPolicyKind, UpstreamLlmProvider};

    fn claude(name: &str) -> ConfiguredAccount {
        ConfiguredAccount::new("claude", name, Some(UpstreamLlmProvider::Anthropic))
    }

    fn codex(name: &str) -> ConfiguredAccount {
        ConfiguredAccount::new("codex", name, Some(UpstreamLlmProvider::Openai))
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn corporate() -> PortableRepoLlmPolicy {
        PortableRepoLlmPolicy {
            repositories: vec![PortableRepoConstraint {
                id: "corp-api".into(),
                allowed_providers: Some(strings(&["Anthropic"])),
                account_sets: vec![strings(&["corp-1", "corp-2"])],
            }],
            preferred_accounts: strings(&["corp-2"]),
        }
    }

    #[test]
    fn evaluation_admits_only_accounts_every_constraint_permits() {
        let proxy_accounts = vec![
            claude("corp-1"),
            claude("corp-2"),
            claude("personal"),
            codex("corp-1"),
        ];
        let policy = corporate().evaluate(&proxy_accounts).expect("permitted");
        // The provider is normalised, codex:corp-1 is filtered by provider,
        // and the preferred account ranks first.
        assert_eq!(
            policy.permitted_accounts,
            vec![claude("corp-2"), claude("corp-1")]
        );
        assert!(policy.restricts());
        assert!(policy.restricts_accounts());
        assert_eq!(policy.preference_tier(&claude("corp-2")), 0);
        assert_eq!(policy.preference_tier(&claude("corp-1")), 1);

        // A persisted allow-list narrows further.
        let narrowed = corporate()
            .with_persisted_allow_lists(None, Some(&strings(&["claude:corp-1"])))
            .evaluate(&proxy_accounts)
            .expect("permitted");
        assert_eq!(narrowed.permitted_accounts, vec![claude("corp-1")]);
        assert!(narrowed.preferred_accounts.is_empty());
    }

    #[test]
    fn evaluation_fails_closed_on_an_empty_intersection() {
        let error = corporate().evaluate(&[claude("personal")]).expect_err("disjoint");
        assert_eq!(error.kind, DisjointRepoPolicyKind::NoPermittedAccount);
        assert_eq!(
            error.code(),
            crate::config::DISJOINT_REPOSITORY_LLM_POLICY_CODE
        );
        assert_eq!(error.restricting_repositories(), vec!["corp-api"]);

        let mut providers = corporate();
        providers.repositories.push(PortableRepoConstraint {
            id: "other".into(),
            allowed_providers: Some(strings(&["openai"])),
            account_sets: Vec::new(),
        });
        let error = providers.evaluate(&[claude("corp-1")]).expect_err("disjoint");
        assert_eq!(
            error.kind,
            DisjointRepoPolicyKind::EmptyProviderIntersection
        );
    }

    #[test]
    fn an_unrestricting_policy_permits_everything_and_validation_bounds_input() {
        let open = PortableRepoLlmPolicy {
            repositories: vec![PortableRepoConstraint {
                id: "oss".into(),
                ..PortableRepoConstraint::default()
            }],
            preferred_accounts: Vec::new(),
        };
        assert!(!open.restricts());
        let accounts = vec![claude("a"), codex("b")];
        assert_eq!(
            open.evaluate(&accounts).expect("open").permitted_accounts.len(),
            2
        );
        assert!(open.validate().is_ok());

        for bad in [
            PortableRepoLlmPolicy {
                repositories: vec![PortableRepoConstraint {
                    id: String::new(),
                    ..PortableRepoConstraint::default()
                }],
                preferred_accounts: Vec::new(),
            },
            PortableRepoLlmPolicy {
                repositories: vec![PortableRepoConstraint {
                    id: "r".into(),
                    allowed_providers: None,
                    account_sets: vec![vec!["bad\ntoken".into()]],
                }],
                preferred_accounts: Vec::new(),
            },
            PortableRepoLlmPolicy {
                repositories: Vec::new(),
                preferred_accounts: vec!["x".repeat(MAX_TOKEN_BYTES + 1)],
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
        // Unknown fields are refused on the wire.
        assert!(
            serde_json::from_str::<PortableRepoLlmPolicy>(r#"{"repositories": [], "extra": 1}"#)
                .is_err()
        );
    }
}
