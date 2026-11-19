// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The operator's settings of the overdue boost (`MAS-AREQ7`,
//! `specs/Credentials-Management.md` § Expiry-weighted ordering): the depletion
//! target `N`, the time constant `τ` and the scale `B` per agent, and `N` per
//! account, read from `[credentials.selection.overdue-boost]`
//! ([`ah_config_types::llm_policy::OverdueBoostConfig`]).
//!
//! One library serves both selection sites (`MAS-INV7`, `MAS-CON1`): the local
//! launcher and the remote proxy host build their [`PolicyWeights`] and their
//! candidates through [`OverdueBoostSettings::weights_for`] and
//! [`OverdueBoostSettings::apply_to_candidates`], so the same configuration
//! orders accounts the same way at both. The configured cap on live sessions per
//! account (`[credentials.selection] max-concurrent-per-account`) reaches both
//! sites through the base weights of [`PolicyWeights::with_configured_cap`]:
//! the launcher reads the table from the user's resolved configuration
//! ([`crate::config::selection_config_from_resolved`]), the proxy host from its
//! configuration file.
//!
//! Defaults stay what [`PolicyWeights::default`] says: 2 days, half a day and the
//! dominant scale. A setting never weakens what `MAS-INV28` and `MAS-INV10`
//! require: `B` stays finite (the config type refuses a non-finite or
//! non-positive scale, and [`PolicyWeights::overdue_scale`] still lifts a `B`
//! below the other terms' spread to just above it), `τ` is positive, and `N`
//! only moves when the boost starts.

use std::collections::BTreeMap;

use ah_config_types::llm_policy::OverdueBoostConfig;
use ah_domain_types::AgentSoftware;

use crate::selection::{AccountCandidate, PolicyWeights};
use crate::types::Account;

/// Why an `[credentials.selection.overdue-boost]` table cannot be used. Every
/// message names the key, so the operator can fix it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OverdueSettingsError {
    /// An `agents` key that is not an agent.
    #[error(
        "[credentials.selection.overdue-boost.agents.{key}]: unknown agent {key:?}; use an agent's name such as \"claude\" or \"codex\""
    )]
    UnknownAgent {
        /// The key as written.
        key: String,
    },
    /// An `accounts` key that is not `<agent>:<name>`.
    #[error(
        "[credentials.selection.overdue-boost.accounts.{key:?}]: the key must be \"<agent>:<account name>\", for example \"claude:work\""
    )]
    BadAccountKey {
        /// The key as written.
        key: String,
    },
    /// Two keys that name one agent or one account (`Claude` and `claude`).
    #[error(
        "[credentials.selection.overdue-boost]: {key:?} is set twice (also spelled another way)"
    )]
    Duplicate {
        /// The normalized key.
        key: String,
    },
    /// A `time-constant` of zero: the boost has no growth rate.
    #[error(
        "[credentials.selection.overdue-boost.agents.{agent}] time-constant must be above zero"
    )]
    ZeroTimeConstant {
        /// The agent key.
        agent: String,
    },
}

/// The depletion target, time constant and scale one agent overrides.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct AgentOverdue {
    target_seconds: Option<f64>,
    tau_seconds: Option<f64>,
    scale: Option<f64>,
}

/// The resolved `[credentials.selection.overdue-boost]` table. The default has
/// no override: every agent and account keeps the shipped defaults.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OverdueBoostSettings {
    /// Per agent, by `cli_arg`.
    agents: BTreeMap<String, AgentOverdue>,
    /// `N` per account, by `<agent cli_arg>:<name>`.
    account_targets: BTreeMap<String, f64>,
}

impl OverdueBoostSettings {
    /// Resolve `config`, or say what is wrong with it. `None` is the default
    /// (no override).
    pub fn from_config(config: Option<&OverdueBoostConfig>) -> Result<Self, OverdueSettingsError> {
        let Some(config) = config else {
            return Ok(Self::default());
        };
        let mut settings = Self::default();
        for (key, agent) in &config.agents {
            let software = key
                .parse::<AgentSoftware>()
                .map_err(|_| OverdueSettingsError::UnknownAgent { key: key.clone() })?;
            let name = software.cli_arg().to_string();
            let tau_seconds = agent.time_constant.map(|tau| tau.as_secs_f64());
            if tau_seconds.is_some_and(|tau| tau <= 0.0) {
                return Err(OverdueSettingsError::ZeroTimeConstant { agent: key.clone() });
            }
            let resolved = AgentOverdue {
                target_seconds: agent.target.map(|target| target.as_secs_f64()),
                tau_seconds,
                scale: agent.scale.map(|scale| scale.get()),
            };
            if settings.agents.insert(name.clone(), resolved).is_some() {
                return Err(OverdueSettingsError::Duplicate { key: name });
            }
        }
        for (key, account) in &config.accounts {
            let bad = || OverdueSettingsError::BadAccountKey { key: key.clone() };
            let (agent, name) = key.split_once(':').ok_or_else(bad)?;
            let software = agent.trim().parse::<AgentSoftware>().map_err(|_| bad())?;
            let name = name.trim();
            if name.is_empty() {
                return Err(bad());
            }
            let Some(target) = account.target else {
                continue;
            };
            let id = account_key(software, name);
            if settings.account_targets.insert(id.clone(), target.as_secs_f64()).is_some() {
                return Err(OverdueSettingsError::Duplicate { key: id });
            }
        }
        Ok(settings)
    }

    /// Whether nothing is overridden.
    pub fn is_default(&self) -> bool {
        self.agents.is_empty() && self.account_targets.is_empty()
    }

    /// `base` with `agent`'s `N`, `τ` and `B` where the operator set them. The
    /// other weights are untouched; `B` is still raised above the other terms'
    /// spread by [`PolicyWeights::overdue_scale`].
    pub fn weights_for(&self, base: PolicyWeights, agent: &AgentSoftware) -> PolicyWeights {
        let Some(overrides) = self.agents.get(agent.cli_arg()) else {
            return base;
        };
        PolicyWeights {
            overdue_target_seconds: overrides.target_seconds.unwrap_or(base.overdue_target_seconds),
            overdue_tau_seconds: overrides.tau_seconds.unwrap_or(base.overdue_tau_seconds),
            w_overdue: overrides.scale.unwrap_or(base.w_overdue),
            ..base
        }
    }

    /// The target `N` the operator set for `account`, in seconds; `None` keeps
    /// its agent's.
    pub fn account_target(&self, account: &Account) -> Option<f64> {
        if self.account_targets.is_empty() {
            return None;
        }
        self.account_targets.get(&account_key(account.agent, &account.name)).copied()
    }

    /// Give each of `candidates` its account's own target
    /// ([`AccountCandidate::overdue_target_seconds`]). A candidate with no
    /// setting is left as it is.
    pub fn apply_to_candidates(&self, candidates: &mut [AccountCandidate]) {
        for candidate in candidates {
            if let Some(target) = self.account_target(&candidate.account) {
                candidate.overdue_target_seconds = Some(target);
            }
        }
    }
}

/// The key of an account in the settings: `<agent cli_arg>:<name>`.
fn account_key(agent: AgentSoftware, name: &str) -> String {
    format!("{}:{name}", agent.cli_arg())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::llm_policy::CredentialSelectionConfig;

    fn settings(toml_text: &str) -> Result<OverdueBoostSettings, OverdueSettingsError> {
        let selection: CredentialSelectionConfig =
            toml::from_str(toml_text).expect("the config layer parses");
        OverdueBoostSettings::from_config(selection.overdue_boost.as_ref())
    }

    /// Unset, nothing changes: the shipped defaults of 2 days, half a day and the
    /// dominant scale, and no per-account target.
    #[test]
    fn t_unset_settings_keep_the_defaults() {
        let unset = OverdueBoostSettings::from_config(None).expect("none");
        assert!(unset.is_default());
        let defaults = PolicyWeights::default();
        let weights = unset.weights_for(defaults, &AgentSoftware::Claude);
        assert_eq!(weights.overdue_target_seconds, 2.0 * 86_400.0);
        assert_eq!(weights.overdue_tau_seconds, 43_200.0);
        assert_eq!(weights.w_overdue, defaults.w_overdue);
        assert_eq!(
            unset.account_target(&Account::new("work".into(), AgentSoftware::Claude)),
            None
        );
        // An empty table is the default too.
        assert!(settings("[overdue-boost]").expect("empty").is_default());
    }

    /// `N`, `τ` and `B` per agent apply to that agent only; `N` per account
    /// applies to that account only and keeps its agent's `τ` and `B`.
    #[test]
    fn t_settings_apply_per_agent_and_per_account() {
        let resolved = settings(
            r#"
            [overdue-boost.agents.claude]
            target = "3d"
            time-constant = "6h"
            scale = 4000
            [overdue-boost.agents.codex]
            target = "1d"
            [overdue-boost.accounts."claude:work"]
            target = "4d"
            "#,
        )
        .expect("valid");
        let base = PolicyWeights::default();
        let claude = resolved.weights_for(base, &AgentSoftware::Claude);
        assert_eq!(claude.overdue_target_seconds, 3.0 * 86_400.0);
        assert_eq!(claude.overdue_tau_seconds, 21_600.0);
        assert_eq!(claude.w_overdue, 4000.0);
        // Everything else is the base's.
        assert_eq!(claude.w_pressure, base.w_pressure);
        assert_eq!(
            claude.max_concurrent_per_account,
            base.max_concurrent_per_account
        );
        // Codex sets only its target; τ and B stay at the defaults.
        let codex = resolved.weights_for(base, &AgentSoftware::Codex);
        assert_eq!(codex.overdue_target_seconds, 86_400.0);
        assert_eq!(codex.overdue_tau_seconds, base.overdue_tau_seconds);
        assert_eq!(codex.w_overdue, base.w_overdue);
        // An agent with no entry is the base.
        let gemini = resolved.weights_for(base, &AgentSoftware::Gemini);
        assert_eq!(gemini.overdue_target_seconds, base.overdue_target_seconds);
        // The account's own target, for that account of that agent only.
        let work = Account::new("work".into(), AgentSoftware::Claude);
        let other = Account::new("other".into(), AgentSoftware::Claude);
        let codex_work = Account::new("work".into(), AgentSoftware::Codex);
        assert_eq!(resolved.account_target(&work), Some(4.0 * 86_400.0));
        assert_eq!(resolved.account_target(&other), None);
        assert_eq!(resolved.account_target(&codex_work), None);
    }

    /// A key that is no agent or no `<agent>:<name>`, a zero `τ` and a key set
    /// twice are refused with a message that names the key.
    #[test]
    fn t_invalid_settings_are_refused_with_the_key() {
        for (text, needle) in [
            (
                "[overdue-boost.agents.nonesuch]\ntarget = \"1d\"",
                "nonesuch",
            ),
            (
                "[overdue-boost.accounts.work]\ntarget = \"1d\"",
                "<agent>:<account name>",
            ),
            (
                "[overdue-boost.accounts.\"claude:\"]\ntarget = \"1d\"",
                "<agent>:<account name>",
            ),
            (
                "[overdue-boost.accounts.\"nonesuch:a\"]\ntarget = \"1d\"",
                "<agent>:<account name>",
            ),
            (
                "[overdue-boost.agents.claude]\ntime-constant = \"0s\"",
                "above zero",
            ),
            (
                "[overdue-boost.agents.claude]\ntarget = \"1d\"\n[overdue-boost.agents.Claude]\ntarget = \"2d\"",
                "set twice",
            ),
        ] {
            let error = settings(text).expect_err(text);
            assert!(error.to_string().contains(needle), "{text}: {error}");
        }
    }

    /// `apply_to_candidates` sets the account's own target on the candidates
    /// of the overridden accounts and leaves the others at the agent's.
    #[test]
    fn t_apply_to_candidates_sets_only_the_overridden_accounts() {
        let resolved =
            settings("[overdue-boost.accounts.\"claude:work\"]\ntarget = \"1d\"\n").expect("valid");
        let mut candidates = vec![
            AccountCandidate {
                account: Account::new("work".into(), AgentSoftware::Claude),
                limits: crate::AccountLimits::default(),
                concurrent_sessions: 0,
                overdue_target_seconds: None,
            },
            AccountCandidate {
                account: Account::new("other".into(), AgentSoftware::Claude),
                limits: crate::AccountLimits::default(),
                concurrent_sessions: 0,
                overdue_target_seconds: None,
            },
        ];
        resolved.apply_to_candidates(&mut candidates);
        assert_eq!(candidates[0].overdue_target_seconds, Some(86_400.0));
        assert_eq!(candidates[1].overdue_target_seconds, None);
    }
}
