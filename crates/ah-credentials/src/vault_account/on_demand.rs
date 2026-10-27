// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unattended minting of a credential in an existing account
//! (`specs/Vault-Account-Credentials-Operations.md` § Minting a credential in
//! an existing account, decision Q85, path 3; the autonomy dial of
//! `specs/Credential-Automation.md` § Unattended Authentication).
//!
//! A local launch that names an account with no credential on this device
//! is refused (`credential_held_elsewhere`), unless the operator opted the
//! account in to unattended minting on this device:
//!
//! ```toml
//! [credentials.minting]
//! on-demand-accounts = ["codex:work-a"]
//! ```
//!
//! [`on_demand_decision`] is the whole rule: an account listed there, at an
//! autonomy level of `StoredFactors` or higher, with the factors its login
//! needs enrolled, a known identity (an unattended login never asserts one)
//! and an unattended login Agent Harbor can run for its agent, is minted in
//! unattended; anything else is refused naming the commands that mint a
//! credential, and under `HumanAlways` a `LoginRequest` is raised. Auto
//! selection never mints: it chooses among accounts with a credential here.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::two_factor::AutonomyLevel;
use crate::types::Account;

use super::selector::Selector;

/// `[credentials.minting]` of the user configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct MintingConfig {
    /// The accounts (`<agent>:<name>`, or `<name>` for that name under every
    /// agent) this device's daemon may mint a credential in unattended, when
    /// a local launch names one and the device has no credential of it.
    /// Empty by default: every mint is a sign-in the provider sees, and a
    /// token family to keep, so it is opt-in per account.
    #[serde(default)]
    pub on_demand_accounts: Vec<String>,
}

impl MintingConfig {
    /// Whether `account` is listed in `on-demand-accounts`. An entry that is
    /// not a valid account selector (or names a credential) lists nothing.
    pub fn lists(&self, account: &Account) -> bool {
        self.on_demand_accounts.iter().any(|entry| {
            Selector::parse(entry).is_ok_and(|selector| {
                !selector.is_credential() && selector.matches_account(account)
            })
        })
    }
}

/// What the decision is made from.
#[derive(Debug, Clone, Copy)]
pub struct OnDemandInput {
    /// The launch named the account (`--account`); `false` for auto
    /// selection, which never mints.
    pub named_by_launch: bool,
    /// The account is listed in `[credentials.minting] on-demand-accounts`.
    pub listed: bool,
    /// The account's autonomy level.
    pub autonomy: AutonomyLevel,
    /// The factors the account's unattended login needs are enrolled.
    pub factors_enrolled: bool,
    /// The account's identity is known (an unattended login never asserts).
    pub identity_known: bool,
    /// Agent Harbor has an unattended login (a provider login adapter) for
    /// the account's agent.
    pub unattended_login_available: bool,
}

/// The decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDemandDecision {
    /// Mint a credential in the account with an unattended login
    /// (`minted_by = "unattended-login"`), then launch with it.
    MintUnattended,
    /// Refuse the launch (`credential_held_elsewhere`), naming the commands
    /// that mint a credential; `why` says why no unattended login runs.
    Refuse {
        /// Why the daemon does not mint.
        why: &'static str,
    },
    /// Refuse the launch and raise a `LoginRequest` for the operator
    /// (`HumanAlways`).
    RaiseLoginRequest,
}

/// Whether the daemon mints a credential for a local launch of an account
/// with no credential on this device (see the module documentation).
pub fn on_demand_decision(input: OnDemandInput) -> OnDemandDecision {
    if !input.named_by_launch {
        return OnDemandDecision::Refuse {
            why: "auto selection never mints; it chooses among accounts with a credential on \
                  this device",
        };
    }
    if input.autonomy == AutonomyLevel::HumanAlways {
        return OnDemandDecision::RaiseLoginRequest;
    }
    if !input.listed {
        return OnDemandDecision::Refuse {
            why: "the account is not listed in [credentials.minting] on-demand-accounts",
        };
    }
    if !input.unattended_login_available {
        return OnDemandDecision::Refuse {
            why: "Agent Harbor has no unattended login for this agent",
        };
    }
    if !input.identity_known {
        return OnDemandDecision::Refuse {
            why: "the account's identity is unknown, and an unattended login never asserts it",
        };
    }
    if !input.factors_enrolled {
        return OnDemandDecision::Refuse {
            why: "the factors the account's login needs are not enrolled",
        };
    }
    OnDemandDecision::MintUnattended
}

/// The commands that mint a credential in `account` on this device, for a
/// refusal's message (Q85: the launch is refused "now naming the commands
/// above").
pub fn mint_commands(account: &Account) -> String {
    let agent = account.agent.cli_arg();
    let name = &account.name;
    let mut commands = vec![format!("`ah credentials add {agent} {name}`")];
    if matches!(
        account.agent,
        crate::types::AgentSoftware::Codex
            | crate::types::AgentSoftware::Claude
            | crate::types::AgentSoftware::Gemini
    ) {
        commands.push(format!(
            "`ah credentials mint --provider {agent} --account {name}`"
        ));
    }
    if account.agent == crate::types::AgentSoftware::Codex {
        commands.push(format!(
            "`ah credentials mint --provider codex --account {name} --device-code` (no browser \
             here)"
        ));
    }
    commands.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestLog;
    use crate::types::AgentSoftware;

    fn input() -> OnDemandInput {
        OnDemandInput {
            named_by_launch: true,
            listed: true,
            autonomy: AutonomyLevel::StoredFactors,
            factors_enrolled: true,
            identity_known: true,
            unattended_login_available: true,
        }
    }

    /// Every condition of Q85 path 3, one at a time.
    #[test]
    fn the_daemon_mints_only_within_the_accounts_autonomy() {
        let _log = TestLog::new("vault_on_demand_decision");
        assert_eq!(
            on_demand_decision(input()),
            OnDemandDecision::MintUnattended
        );
        assert_eq!(
            on_demand_decision(OnDemandInput {
                autonomy: AutonomyLevel::PlusSms,
                ..input()
            }),
            OnDemandDecision::MintUnattended
        );
        assert_eq!(
            on_demand_decision(OnDemandInput {
                autonomy: AutonomyLevel::HumanAlways,
                ..input()
            }),
            OnDemandDecision::RaiseLoginRequest
        );
        for refused in [
            OnDemandInput {
                named_by_launch: false,
                ..input()
            },
            OnDemandInput {
                listed: false,
                ..input()
            },
            OnDemandInput {
                factors_enrolled: false,
                ..input()
            },
            OnDemandInput {
                identity_known: false,
                ..input()
            },
            OnDemandInput {
                unattended_login_available: false,
                ..input()
            },
        ] {
            assert!(
                matches!(on_demand_decision(refused), OnDemandDecision::Refuse { .. }),
                "{refused:?}"
            );
        }
    }

    /// `on-demand-accounts` takes account selectors; the default lists none.
    #[test]
    fn on_demand_accounts_are_account_selectors() {
        let _log = TestLog::new("vault_on_demand_config");
        let work = Account::new("work-a".into(), AgentSoftware::Codex);
        let claude = Account::new("work-a".into(), AgentSoftware::Claude);
        assert!(!MintingConfig::default().lists(&work));
        let config: MintingConfig =
            serde_json::from_value(serde_json::json!({"on-demand-accounts": ["codex:work-a"]}))
                .unwrap();
        assert!(config.lists(&work) && !config.lists(&claude));
        let any_agent = MintingConfig {
            on_demand_accounts: vec!["work-a".into(), "codex:work-a/laptop".into(), "".into()],
        };
        assert!(any_agent.lists(&claude));
        assert!(mint_commands(&work).contains("--device-code"));
        assert!(!mint_commands(&claude).contains("--device-code"));
    }
}
