// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Account and credential selectors
//! (`specs/Vault-Account-Credentials-Operations.md` § Retire and remove at both
//! levels, decision Q89; `specs/CLI/credentials.md`).
//!
//! | Form | Names |
//! | --- | --- |
//! | `<agent>:<name>` | one account (a name or an alias) |
//! | `<name>` | that name under every agent |
//! | `<agent>:<name>/<credential>` | one credential of one account (its label or id) |
//! | `<name>/<credential>` | that credential under every agent that has such an account and credential |
//!
//! `/` cannot occur in an account name (the name is a directory), so the
//! last form is unambiguous. An `<agent>:` prefix names an agent only when it
//! is one (`ah credentials add <AGENT>` spelling); any other prefix is part of
//! the name, as `push --account` has always read it.
//!
//! The parsing is shared by every command that takes a selector (`retire`,
//! `remove`, `reauth`, `verify`, `--account` of `push` and `sync`).

use crate::types::{Account, AgentSoftware};
use crate::validation::validate_account_name;

use super::view::LocalCredential;

/// A parsed selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    /// The agent, when the selector names one.
    pub agent: Option<AgentSoftware>,
    /// The account name or alias.
    pub account: String,
    /// The credential label or id, for a credential selector.
    pub credential: Option<String>,
}

/// Why a selector does not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SelectorError {
    /// Nothing was given.
    #[error("an account selector needs an account name (`<agent>:<name>` or `<name>`)")]
    Empty,
    /// `<name>/` with no credential, or more than one `/`.
    #[error(
        "`{0}` is not a selector: a credential selector is `<agent>:<name>/<credential>` or \
         `<name>/<credential>`, with one `/`"
    )]
    Malformed(String),
    /// The account part is not a valid account name.
    #[error("`{selector}`: {reason}")]
    InvalidName { selector: String, reason: String },
}

impl Selector {
    /// Parse `text`.
    pub fn parse(text: &str) -> Result<Self, SelectorError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(SelectorError::Empty);
        }
        let (agent, rest) = match text.split_once(':') {
            Some((agent, rest)) if !rest.is_empty() => match agent.parse::<AgentSoftware>() {
                Ok(agent) => (Some(agent), rest),
                Err(_) => (None, text),
            },
            _ => (None, text),
        };
        let (account, credential) = match rest.split_once('/') {
            None => (rest, None),
            Some((account, credential)) => {
                if account.is_empty() || credential.is_empty() || credential.contains('/') {
                    return Err(SelectorError::Malformed(text.to_string()));
                }
                (account, Some(credential.to_string()))
            }
        };
        validate_account_name(account).map_err(|error| SelectorError::InvalidName {
            selector: text.to_string(),
            reason: error.to_string(),
        })?;
        Ok(Self {
            agent,
            account: account.to_string(),
            credential,
        })
    }

    /// Whether this selector names a credential rather than an account.
    pub fn is_credential(&self) -> bool {
        self.credential.is_some()
    }

    /// Whether `account` is the account this selector names (by name or
    /// alias, and by agent when it gives one).
    pub fn matches_account(&self, account: &Account) -> bool {
        self.agent.is_none_or(|agent| agent == account.agent)
            && (account.name == self.account || account.has_alias(&self.account))
    }

    /// Whether `credential` (of an account [`matches_account`] accepted) is
    /// the credential this selector names, by label or id. An account
    /// selector names every credential of the account.
    ///
    /// [`matches_account`]: Self::matches_account
    pub fn matches_credential(&self, credential: &LocalCredential) -> bool {
        match &self.credential {
            None => true,
            Some(wanted) => credential.label == *wanted || credential.id == *wanted,
        }
    }

    /// The canonical spelling: `<agent>:<name>[/<credential>]`, or without
    /// the agent when the selector names none.
    pub fn display(&self) -> String {
        let account = match self.agent {
            Some(agent) => format!("{}:{}", agent.cli_arg(), self.account),
            None => self.account.clone(),
        };
        match &self.credential {
            Some(credential) => format!("{account}/{credential}"),
            None => account,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestLog;
    use crate::vault_account::entry::{CredentialReuse, EntryState};

    fn credential(id: &str, label: &str) -> LocalCredential {
        LocalCredential {
            id: id.into(),
            label: label.into(),
            kind: CredentialReuse::NonReusable,
            state: EntryState::Active,
            ..LocalCredential::default()
        }
    }

    #[test]
    fn every_selector_form_parses() {
        let log = TestLog::new("vault_selector_forms");
        let account = Selector::parse("codex:work-a").unwrap();
        log.append(format!("{account:?}"));
        assert_eq!(account.agent, Some(AgentSoftware::Codex));
        assert_eq!(account.account, "work-a");
        assert!(!account.is_credential());

        let name_only = Selector::parse("work-a").unwrap();
        assert_eq!(name_only.agent, None);

        let credential = Selector::parse("codex:work-a/laptop").unwrap();
        assert_eq!(credential.credential.as_deref(), Some("laptop"));
        assert_eq!(credential.display(), "codex:work-a/laptop");

        let by_id = Selector::parse("work-a/c-3f9a1c2b7d10").unwrap();
        assert_eq!(by_id.agent, None);
        assert_eq!(by_id.credential.as_deref(), Some("c-3f9a1c2b7d10"));

        // A prefix that is not an agent is part of the name, as `--account`
        // has always read it; a name cannot hold `:`, so it is refused.
        assert!(matches!(
            Selector::parse("nota-agent:x"),
            Err(SelectorError::InvalidName { .. })
        ));
    }

    #[test]
    fn malformed_selectors_are_refused() {
        let _log = TestLog::new("vault_selector_malformed");
        for text in [
            "",
            "  ",
            "work-a/",
            "/laptop",
            "codex:work-a/a/b",
            "codex:/laptop",
        ] {
            assert!(Selector::parse(text).is_err(), "{text:?}");
        }
        assert!(matches!(
            Selector::parse("work-a/"),
            Err(SelectorError::Malformed(_))
        ));
        assert_eq!(Selector::parse(""), Err(SelectorError::Empty));
    }

    /// A label shared by two accounts is named per account by
    /// `<name>/<credential>`, and across agents by the name alone.
    #[test]
    fn a_label_shared_by_two_accounts_selects_per_account() {
        let _log = TestLog::new("vault_selector_shared_label");
        let mut work_a = Account::new("work-a".into(), AgentSoftware::Codex);
        work_a.credentials = vec![credential("c-000000000001", "laptop")];
        let mut work_b = Account::new("work-b".into(), AgentSoftware::Codex);
        work_b.credentials = vec![credential("c-000000000002", "laptop")];
        let mut grok_a = Account::new("work-a".into(), AgentSoftware::Grok);
        grok_a.add_alias("alias-a".into());

        let selector = Selector::parse("work-a/laptop").unwrap();
        assert!(selector.matches_account(&work_a));
        assert!(!selector.matches_account(&work_b));
        assert!(
            selector.matches_account(&grok_a),
            "no agent: every agent's work-a"
        );
        assert!(selector.matches_credential(&work_a.credentials[0]));

        let codex_only = Selector::parse("codex:work-a/laptop").unwrap();
        assert!(!codex_only.matches_account(&grok_a));
        let by_id = Selector::parse("codex:work-b/c-000000000002").unwrap();
        assert!(by_id.matches_account(&work_b));
        assert!(by_id.matches_credential(&work_b.credentials[0]));
        assert!(!by_id.matches_credential(&work_a.credentials[0]));
        // An alias names the account.
        assert!(Selector::parse("grok:alias-a").unwrap().matches_account(&grok_a));
    }
}
