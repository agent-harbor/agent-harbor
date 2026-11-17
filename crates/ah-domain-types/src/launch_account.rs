// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account of a launch: what an `agents[]` entry's `settings` say about
//! which LLM account the agent runs on.
//!
//! This is the one definition shared by every surface that starts an agent
//! (ACCP-AREQ2 of `specs/Credentials-Management.md`,
//! `specs/REST-Service/API.md` § "Create Task / Session: the account of a
//! launch"):
//!
//! | `settings` key      | Meaning                                              | Launcher flag               |
//! | ------------------- | ---------------------------------------------------- | --------------------------- |
//! | `account`           | pin the launch to this account, never switched later | `--account NAME`            |
//! | `accountsStrategy`  | leave the account to this selection strategy         | `--accounts-strategy NAME`  |
//! | neither             | the default strategy, `balanced`                     | nothing                     |
//!
//! At most one of the two keys may be present. The strategy names are the ones
//! the pickers list and the servers serve (ASTR-AREQ1 of
//! `specs/Remote-LLM-Proxy-Account-Selection.md`): `balanced` (the default),
//! `highest-limit` and `round-robin`; `auto` is accepted wherever a strategy
//! name is, as an alias of `balanced`. The default strategy is not a flag:
//! "omits it for the default strategy `balanced`, so that launch is what a
//! launch without `--account` is".
//!
//! The functions here are pure (no I/O) so the TUI, the REST server's
//! validation and its launcher, and the tests all read one rule.

use std::collections::HashMap;
use std::fmt;

use serde_json::Value;

/// The `settings` key that pins a launch to an account.
pub const SETTING_ACCOUNT: &str = "account";
/// The `settings` key that names a selection strategy.
pub const SETTING_ACCOUNTS_STRATEGY: &str = "accountsStrategy";

/// An automatic-selection strategy a picker lists and a server serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccountStrategy {
    /// The scored selection; the default. Its alias is `auto`.
    Balanced,
    /// The account with the most headroom in its binding window first.
    HighestLimit,
    /// The least recently used account first.
    RoundRobin,
}

impl AccountStrategy {
    /// Every served strategy, the default first, then `highest-limit` and
    /// `round-robin`: the order of the picker's Auto entries (ACCP-AREQ1).
    pub const SERVED: [AccountStrategy; 3] = [
        AccountStrategy::Balanced,
        AccountStrategy::HighestLimit,
        AccountStrategy::RoundRobin,
    ];

    /// The name the pickers list, the requests carry and the launcher flag
    /// takes.
    pub fn name(self) -> &'static str {
        match self {
            AccountStrategy::Balanced => "balanced",
            AccountStrategy::HighestLimit => "highest-limit",
            AccountStrategy::RoundRobin => "round-robin",
        }
    }

    /// The picker's title for the strategy.
    pub fn title(self) -> &'static str {
        match self {
            AccountStrategy::Balanced => "Balanced (default)",
            AccountStrategy::HighestLimit => "Highest limit",
            AccountStrategy::RoundRobin => "Round robin",
        }
    }

    /// The picker's one-line description of the strategy.
    pub fn description(self) -> &'static str {
        match self {
            AccountStrategy::Balanced => {
                "Prefers preferred accounts, then weighs load, health and usage windows"
            }
            AccountStrategy::HighestLimit => "The account with the most headroom first",
            AccountStrategy::RoundRobin => "The least recently used account first",
        }
    }

    /// Whether this is the default strategy.
    pub fn is_default(self) -> bool {
        self == AccountStrategy::Balanced
    }

    /// Read a strategy name: a served name, or `auto` (the alias of
    /// `balanced`). Case and surrounding whitespace do not matter. A name the
    /// component does not serve is an [`UnknownStrategy`] that lists the
    /// served names.
    pub fn parse(name: &str) -> Result<AccountStrategy, UnknownStrategy> {
        let wanted = name.trim().to_ascii_lowercase();
        if wanted == "auto" {
            return Ok(AccountStrategy::Balanced);
        }
        AccountStrategy::SERVED
            .into_iter()
            .find(|strategy| strategy.name() == wanted)
            .ok_or_else(|| UnknownStrategy {
                name: name.trim().to_string(),
            })
    }

    /// The names of [`Self::SERVED`], for diagnostics.
    pub fn served_names() -> Vec<&'static str> {
        AccountStrategy::SERVED.iter().map(|strategy| strategy.name()).collect()
    }
}

/// A strategy name no served strategy has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownStrategy {
    /// The name as the caller wrote it.
    pub name: String,
}

impl fmt::Display for UnknownStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown account strategy {:?}; the served strategies are {}",
            self.name,
            AccountStrategy::served_names().join(", ")
        )
    }
}

impl std::error::Error for UnknownStrategy {}

/// What a launch chose for its account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountChoice {
    /// An automatic strategy picks the account (`balanced` unless another was
    /// named).
    Strategy(AccountStrategy),
    /// The launch is pinned to this account.
    Account(String),
}

impl Default for AccountChoice {
    fn default() -> Self {
        AccountChoice::Strategy(AccountStrategy::Balanced)
    }
}

/// A launch's account settings that cannot be honoured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountChoiceError {
    /// Both `account` and `accountsStrategy` are present for one agent.
    BothNamed,
    /// `account` is not a usable account name (not a string, empty, or one a
    /// launcher would read as a flag).
    InvalidAccount(String),
    /// `accountsStrategy` is not a string.
    InvalidStrategyType,
    /// `accountsStrategy` names a strategy that is not served.
    UnknownStrategy(UnknownStrategy),
}

impl fmt::Display for AccountChoiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AccountChoiceError::BothNamed => write!(
                f,
                "settings.account and settings.accountsStrategy cannot both be set for one agent: \
                 an account pins the launch, a strategy leaves the choice to the policy"
            ),
            AccountChoiceError::InvalidAccount(reason) => {
                write!(f, "settings.account {reason}")
            }
            AccountChoiceError::InvalidStrategyType => {
                write!(f, "settings.accountsStrategy must be a string")
            }
            AccountChoiceError::UnknownStrategy(unknown) => write!(f, "{unknown}"),
        }
    }
}

impl std::error::Error for AccountChoiceError {}

impl AccountChoice {
    /// Read the choice from an `agents[]` entry's `settings`.
    ///
    /// A key that is absent or JSON `null` is not named. An account name must
    /// be a non-empty string that does not begin with `-` (the launcher would
    /// read it as a flag, `--account --no-sandbox`).
    pub fn from_settings(settings: &HashMap<String, Value>) -> Result<Self, AccountChoiceError> {
        let named = |key: &str| settings.get(key).filter(|value| !value.is_null());
        match (named(SETTING_ACCOUNT), named(SETTING_ACCOUNTS_STRATEGY)) {
            (Some(_), Some(_)) => Err(AccountChoiceError::BothNamed),
            (Some(account), None) => {
                let name = account.as_str().ok_or_else(|| {
                    AccountChoiceError::InvalidAccount("must be a string".to_string())
                })?;
                let name = name.trim();
                if name.is_empty() {
                    return Err(AccountChoiceError::InvalidAccount(
                        "must not be empty".to_string(),
                    ));
                }
                if name.starts_with('-') {
                    return Err(AccountChoiceError::InvalidAccount(
                        "must be an account name, not a flag".to_string(),
                    ));
                }
                Ok(AccountChoice::Account(name.to_string()))
            }
            (None, Some(strategy)) => {
                let name = strategy.as_str().ok_or(AccountChoiceError::InvalidStrategyType)?;
                AccountStrategy::parse(name)
                    .map(AccountChoice::Strategy)
                    .map_err(AccountChoiceError::UnknownStrategy)
            }
            (None, None) => Ok(AccountChoice::default()),
        }
    }

    /// The launcher flags that carry the choice: `--account NAME` for an
    /// account, `--accounts-strategy NAME` for a strategy other than the
    /// default, and nothing for the default strategy.
    pub fn cli_args(&self) -> Vec<String> {
        match self {
            AccountChoice::Account(name) => vec!["--account".to_string(), name.clone()],
            AccountChoice::Strategy(strategy) if strategy.is_default() => Vec::new(),
            AccountChoice::Strategy(strategy) => {
                vec![
                    "--accounts-strategy".to_string(),
                    strategy.name().to_string(),
                ]
            }
        }
    }

    /// The `settings` entries that carry the choice: `account` for an account,
    /// `accountsStrategy` for a strategy other than the default, and nothing
    /// for the default strategy. The inverse of [`Self::from_settings`].
    pub fn to_settings(&self) -> HashMap<String, Value> {
        let mut settings = HashMap::new();
        match self {
            AccountChoice::Account(name) => {
                settings.insert(SETTING_ACCOUNT.to_string(), Value::String(name.clone()));
            }
            AccountChoice::Strategy(strategy) if strategy.is_default() => {}
            AccountChoice::Strategy(strategy) => {
                settings.insert(
                    SETTING_ACCOUNTS_STRATEGY.to_string(),
                    Value::String(strategy.name().to_string()),
                );
            }
        }
        settings
    }

    /// The row's text in the advanced launch options (Task-Entry-TUI-PRD.md
    /// § 6.3.5): `Auto · balanced`, `Auto · <strategy>` or the account's name.
    pub fn display(&self) -> String {
        match self {
            AccountChoice::Account(name) => name.clone(),
            AccountChoice::Strategy(strategy) => format!("Auto \u{b7} {}", strategy.name()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings(value: Value) -> HashMap<String, Value> {
        serde_json::from_value(value).expect("an object of settings")
    }

    #[test]
    fn no_keys_is_the_default_strategy_and_adds_no_flag() {
        let choice = AccountChoice::from_settings(&settings(json!({}))).expect("default");
        assert_eq!(choice, AccountChoice::Strategy(AccountStrategy::Balanced));
        assert!(choice.cli_args().is_empty());
        assert!(choice.to_settings().is_empty());
        assert_eq!(choice.display(), "Auto \u{b7} balanced");
    }

    #[test]
    fn null_keys_are_not_named() {
        let choice = AccountChoice::from_settings(&settings(
            json!({ "account": null, "accountsStrategy": null }),
        ))
        .expect("null is absent");
        assert_eq!(choice, AccountChoice::default());
    }

    #[test]
    fn auto_is_the_alias_of_balanced() {
        for spelling in ["auto", "Auto", " AUTO ", "balanced"] {
            let choice =
                AccountChoice::from_settings(&settings(json!({ "accountsStrategy": spelling })))
                    .expect("alias");
            assert_eq!(choice, AccountChoice::default(), "{spelling:?}");
            assert!(choice.cli_args().is_empty(), "{spelling:?}");
        }
    }

    #[test]
    fn other_strategies_and_accounts_become_the_documented_flags() {
        let choice =
            AccountChoice::from_settings(&settings(json!({ "accountsStrategy": "highest-limit" })))
                .expect("served");
        assert_eq!(choice.cli_args(), ["--accounts-strategy", "highest-limit"]);
        let choice =
            AccountChoice::from_settings(&settings(json!({ "accountsStrategy": "round-robin" })))
                .expect("served");
        assert_eq!(choice.cli_args(), ["--accounts-strategy", "round-robin"]);
        let choice =
            AccountChoice::from_settings(&settings(json!({ "account": "work" }))).expect("account");
        assert_eq!(choice.cli_args(), ["--account", "work"]);
        assert_eq!(choice.display(), "work");
    }

    #[test]
    fn to_settings_is_the_inverse_of_from_settings() {
        for choice in [
            AccountChoice::default(),
            AccountChoice::Account("work".to_string()),
            AccountChoice::Strategy(AccountStrategy::HighestLimit),
            AccountChoice::Strategy(AccountStrategy::RoundRobin),
        ] {
            assert_eq!(
                AccountChoice::from_settings(&choice.to_settings()).as_ref(),
                Ok(&choice)
            );
        }
    }

    #[test]
    fn refusals() {
        assert_eq!(
            AccountChoice::from_settings(&settings(
                json!({ "account": "work", "accountsStrategy": "round-robin" })
            )),
            Err(AccountChoiceError::BothNamed)
        );
        // `default` is a local strategy, but no picker lists it and no server serves it.
        let unknown =
            AccountChoice::from_settings(&settings(json!({ "accountsStrategy": "default" })))
                .expect_err("not served");
        assert_eq!(
            unknown.to_string(),
            "unknown account strategy \"default\"; the served strategies are balanced, \
             highest-limit, round-robin"
        );
        for bad in [json!(7), json!(""), json!("  "), json!("--no-sandbox")] {
            assert!(
                matches!(
                    AccountChoice::from_settings(&settings(json!({ "account": bad }))),
                    Err(AccountChoiceError::InvalidAccount(_))
                ),
                "{bad}"
            );
        }
        assert_eq!(
            AccountChoice::from_settings(&settings(json!({ "accountsStrategy": 3 }))),
            Err(AccountChoiceError::InvalidStrategyType)
        );
    }
}
