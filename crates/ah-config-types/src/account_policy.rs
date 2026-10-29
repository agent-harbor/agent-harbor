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

/// One account's repository policy at one configuration layer.
///
/// Each dimension is optional, and an omitted dimension is unrestricted (⊤)
/// at this layer. The dimensions AND together. As in
/// [`crate::repo::RepoLlmPolicyConfig`], every value is a plain string rather
/// than a closed enum: a spelling the resolver does not know matches no
/// repository and therefore **excludes** (fails closed), whereas a closed enum
/// would make the whole layer fail to load and contribute no restriction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
