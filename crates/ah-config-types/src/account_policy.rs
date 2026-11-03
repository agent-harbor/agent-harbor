// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Account-centric repository policy: the stored form
//! (`specs/Fleet-Account-Repo-Policy.md` §"The compile target", PROPOSAL P1).
//!
//! The operator states a restriction **on the account**:
//!
//! ```toml
//! [credentials.account-policy.work]
//! allowed-classifications = ["open-source"]
//! ```
//!
//! and nothing else is stored. This module holds only the schema, as
//! [`crate::llm_policy`] does for RAR2; the semantics (admission, the
//! per-repository denied set, composition across layers) live in
//! `ah_credentials::account_policy`.
//!
//! The table key is an account token in the `allowed-accounts` grammar: a bare
//! label (`work`, every agent's account of that label) or an agent-qualified
//! token (`claude:work`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::policy_floor::{ConfigScopeTier, SecurityCriticalKey, SecurityValue, narrow_layer};

/// One account's repository policy at one configuration layer.
///
/// Each dimension is optional, and an omitted dimension is unrestricted (⊤)
/// at this layer. The dimensions AND together. As in
/// [`crate::repo::RepoLlmPolicyConfig`], every value is a plain string rather
/// than a closed enum: a spelling the resolver does not know matches no
/// repository and therefore **excludes** (fails closed), whereas a closed enum
/// would make the whole layer fail to load and contribute no restriction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AccountRepoPolicy {
    /// Repository classifications the account may see (`open-source`,
    /// `personal`, `proprietary`). An unclassified repository fails any set
    /// value (deny-elsewhere includes unclassified, INV-4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_classifications: Option<Vec<String>>,
    /// Repository organizations the account may see (compared without regard
    /// to ASCII case, as RAR's `organization` match is).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_organizations: Option<Vec<String>>,
    /// Tags of which the repository must carry at least one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_tags: Option<Vec<String>>,
    /// Repository ids the account may see.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_repos: Option<Vec<String>>,
    /// Repository ids the account may never see. Omitted means the empty set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denied_repos: Option<Vec<String>>,
}

impl AccountRepoPolicy {
    /// Whether the policy restricts anything at all.
    pub fn restricts(&self) -> bool {
        self.allowed_classifications.is_some()
            || self.allowed_organizations.is_some()
            || self.allowed_tags.is_some()
            || self.allowed_repos.is_some()
            || self.denied_repos.as_ref().is_some_and(|repos| !repos.is_empty())
    }
}

/// `[credentials.account-policy]`: one layer's policies, keyed by account token.
pub type AccountPolicyTable = BTreeMap<String, AccountRepoPolicy>;

/// The dotted path of the table in a configuration document.
pub const ACCOUNT_POLICY_PATH: [&str; 2] = ["credentials", "account-policy"];

/// A folded list value as tokens. Only lists are folded here, so any other
/// shape names no token, which narrows to nothing (fail closed).
fn token_list(value: &SecurityValue) -> Vec<String> {
    match value {
        SecurityValue::List(items) => items.clone(),
        _ => Vec::new(),
    }
}

/// One dimension of a policy: its floor key and how to read and write it on
/// [`AccountRepoPolicy`].
struct Dimension {
    key: SecurityCriticalKey,
    get: fn(&AccountRepoPolicy) -> &Option<Vec<String>>,
    set: fn(&mut AccountRepoPolicy, Option<Vec<String>>),
}

const DIMENSIONS: &[Dimension] = &[
    Dimension {
        key: SecurityCriticalKey::CredentialsAccountPolicyAllowedClassifications,
        get: |p| &p.allowed_classifications,
        set: |p, v| p.allowed_classifications = v,
    },
    Dimension {
        key: SecurityCriticalKey::CredentialsAccountPolicyAllowedOrganizations,
        get: |p| &p.allowed_organizations,
        set: |p, v| p.allowed_organizations = v,
    },
    Dimension {
        key: SecurityCriticalKey::CredentialsAccountPolicyAllowedTags,
        get: |p| &p.allowed_tags,
        set: |p, v| p.allowed_tags = v,
    },
    Dimension {
        key: SecurityCriticalKey::CredentialsAccountPolicyAllowedRepos,
        get: |p| &p.allowed_repos,
        set: |p, v| p.allowed_repos = v,
    },
    Dimension {
        key: SecurityCriticalKey::CredentialsAccountPolicyDeniedRepos,
        get: |p| &p.denied_repos,
        set: |p, v| p.denied_repos = v,
    },
];

/// Where one account's effective policy came from: the layers that named it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PolicySource {
    /// The layer's scope tag (`db-org`, `user`, `repo`, …).
    pub scope: String,
    /// What that layer stated for the account.
    pub policy: AccountRepoPolicy,
}

/// The effective account policies of a resolution, with provenance
/// (`specs/Fleet-Account-Repo-Policy.md` FP3; `resolve --explain` reads it).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AccountPolicyResolution {
    /// Each account token's effective policy: every layer's restriction
    /// combined, allowed sets intersected and denied sets united.
    pub effective: AccountPolicyTable,
    /// Each account token's contributing layers, lowest precedence first.
    pub sources: BTreeMap<String, Vec<PolicySource>>,
}

impl AccountPolicyResolution {
    /// Resolve from configuration layers, lowest precedence first, each with
    /// its scope tag, trust tier and document.
    ///
    /// Every layer is folded as **narrow-only** through
    /// [`crate::policy_floor::narrow_layer`], whatever its tier: account
    /// policy only ever removes an account from repositories (P2), so no
    /// layer may lift another layer's restriction. An allowed set is
    /// intersected with the layers below it; a denied set grows. A layer
    /// cannot widen by omission either, since an absent dimension leaves the
    /// value below it standing.
    ///
    /// # Errors
    ///
    /// When a layer's `[credentials.account-policy]` table is malformed (an
    /// unknown dimension, a value that is not a list of strings). The error
    /// names the layer, so a broken layer fails the resolution instead of
    /// silently contributing no restriction.
    pub fn from_layers<'a>(
        layers: impl IntoIterator<Item = (&'a str, ConfigScopeTier, &'a Value)>,
    ) -> Result<Self, String> {
        let mut resolution = Self::default();
        for (scope, _tier, document) in layers {
            let Some(table) = document
                .get(ACCOUNT_POLICY_PATH[0])
                .and_then(|credentials| credentials.get(ACCOUNT_POLICY_PATH[1]))
            else {
                continue;
            };
            let table: AccountPolicyTable = serde_json::from_value(table.clone())
                .map_err(|error| format!("{scope}: [credentials.account-policy]: {error}"))?;
            for (token, policy) in table {
                let token = token.trim().to_string();
                let effective = resolution.effective.entry(token.clone()).or_default();
                for dimension in DIMENSIONS {
                    let Some(requested) = (dimension.get)(&policy) else {
                        continue;
                    };
                    let current = (dimension.get)(effective)
                        .as_ref()
                        .map(|values| SecurityValue::List(values.clone()));
                    let folded = narrow_layer(
                        dimension.key,
                        current.as_ref(),
                        &SecurityValue::List(requested.clone()),
                        false,
                    );
                    (dimension.set)(effective, folded.value.as_ref().map(token_list));
                }
                resolution.sources.entry(token).or_default().push(PolicySource {
                    scope: scope.to_string(),
                    policy,
                });
            }
        }
        Ok(resolution)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_stored_form_round_trips_in_kebab_case() {
        let toml = r#"
[work]
allowed-classifications = ["open-source"]

["claude:company-a"]
allowed-organizations = ["acme"]
denied-repos = ["github.com/acme/secret"]
"#;
        let table: AccountPolicyTable = toml::from_str(toml).expect("parses");
        assert_eq!(
            table["work"].allowed_classifications.as_deref(),
            Some(&["open-source".to_string()][..])
        );
        assert!(table["work"].restricts());
        assert_eq!(
            table["claude:company-a"].denied_repos.as_deref(),
            Some(&["github.com/acme/secret".to_string()][..])
        );
        let back: AccountPolicyTable =
            toml::from_str(&toml::to_string(&table).expect("serialize")).expect("re-parses");
        assert_eq!(back, table);
    }

    #[test]
    fn an_unknown_dimension_is_refused_not_ignored() {
        // A misspelled dimension silently ignored would leave the account
        // unrestricted; refusing it keeps the operator's intent visible.
        let error = toml::from_str::<AccountPolicyTable>("[work]\nallowed-classification = []\n")
            .expect_err("unknown field");
        assert!(
            error.to_string().contains("allowed-classification"),
            "{error}"
        );
    }

    #[test]
    fn an_empty_policy_restricts_nothing() {
        assert!(!AccountRepoPolicy::default().restricts());
        let empty_denies = AccountRepoPolicy {
            denied_repos: Some(vec![]),
            ..Default::default()
        };
        assert!(!empty_denies.restricts());
    }

    fn classes(values: &[&str]) -> Option<Vec<String>> {
        Some(values.iter().map(|value| value.to_string()).collect())
    }

    /// FP3: an org layer's restriction cannot be lifted by a higher layer,
    /// trusted or not: a user layer and an in-tree layer that name a wider
    /// set only intersect with it, and a denied repository stays denied.
    #[test]
    fn no_layer_lifts_another_layers_restriction() {
        let org = json!({"credentials": {"account-policy": {
            "kimi": {"allowed-classifications": ["open-source"], "denied-repos": ["a"]}
        }}});
        let user = json!({"credentials": {"account-policy": {
            "kimi": {"allowed-classifications": ["open-source", "personal"], "denied-repos": []}
        }}});
        let repo = json!({"credentials": {"account-policy": {
            "kimi": {"allowed-classifications": ["personal", "proprietary"]}
        }}});
        let resolution = AccountPolicyResolution::from_layers([
            ("db-org", ConfigScopeTier::Configured, &org),
            ("user", ConfigScopeTier::Configured, &user),
            ("repo", ConfigScopeTier::Untrusted, &repo),
        ])
        .expect("resolves");
        let kimi = &resolution.effective["kimi"];
        assert_eq!(
            kimi.allowed_classifications,
            Some(vec![]),
            "open-source ∩ {{open-source, personal}} ∩ {{personal, proprietary}} = ∅"
        );
        assert_eq!(
            kimi.denied_repos,
            classes(&["a"]),
            "a deny survives an empty list above it"
        );
        let scopes: Vec<&str> =
            resolution.sources["kimi"].iter().map(|source| source.scope.as_str()).collect();
        assert_eq!(scopes, ["db-org", "user", "repo"]);
    }

    #[test]
    fn layers_add_denials_and_accounts() {
        let org = json!({"credentials": {"account-policy": {
            "grok:gmail": {"allowed-classifications": ["open-source"]}
        }}});
        let user = json!({"credentials": {"account-policy": {
            "grok:gmail": {"denied-repos": ["b"]},
            "work": {"allowed-organizations": ["acme"]}
        }}});
        let resolution = AccountPolicyResolution::from_layers([
            ("db-org", ConfigScopeTier::Configured, &org),
            ("user", ConfigScopeTier::Configured, &user),
        ])
        .expect("resolves");
        let gmail = &resolution.effective["grok:gmail"];
        assert_eq!(gmail.allowed_classifications, classes(&["open-source"]));
        assert_eq!(gmail.denied_repos, classes(&["b"]));
        assert_eq!(
            resolution.effective["work"].allowed_organizations,
            classes(&["acme"])
        );
    }

    #[test]
    fn a_malformed_layer_fails_the_resolution_naming_it() {
        let broken = json!({"credentials": {"account-policy": {
            "kimi": {"allowed-classification": ["open-source"]}
        }}});
        let error = AccountPolicyResolution::from_layers([(
            "db-org",
            ConfigScopeTier::Configured,
            &broken,
        )])
        .expect_err("unknown dimension");
        assert!(error.starts_with("db-org:"), "{error}");
        let empty = AccountPolicyResolution::from_layers([(
            "user",
            ConfigScopeTier::Configured,
            &json!({}),
        )])
        .expect("no table");
        assert!(empty.effective.is_empty());
    }

    #[test]
    fn concrete_paths_classify_as_the_templated_keys() {
        use crate::policy_floor::{KeyClass, account_policy_key, classify_key};
        assert_eq!(
            account_policy_key("credentials.account-policy.claude:work.allowed-classifications"),
            Some(SecurityCriticalKey::CredentialsAccountPolicyAllowedClassifications)
        );
        assert_eq!(
            account_policy_key("credentials.account-policy.work.denied-repos"),
            Some(SecurityCriticalKey::CredentialsAccountPolicyDeniedRepos)
        );
        assert_eq!(
            account_policy_key("credentials.account-policy..denied-repos"),
            None
        );
        assert_eq!(
            account_policy_key("credentials.account-policy.a.b.denied-repos"),
            None
        );
        assert!(matches!(
            classify_key("credentials.account-policy.kimi.allowed-tags"),
            KeyClass::SecurityCritical(SecurityCriticalKey::CredentialsAccountPolicyAllowedTags)
        ));
    }
}
