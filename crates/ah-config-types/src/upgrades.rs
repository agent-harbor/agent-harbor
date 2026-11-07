// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[upgrades]` — what happens to running sessions when a new third-party
//! agent executable is installed (`specs/Live-Upgrades.md` § Policy).
//!
//! ```toml
//! [upgrades]
//! agent-policy = "new-sessions"   # or "eager"; the fleet sets "eager"
//! wait-for-background = "0"       # a duration
//! [upgrades.agents.codex]
//! policy = "eager"                # overrides agent-policy for codex
//! ```
//!
//! There is no runner policy: an Agent Harbor update alone never restarts an
//! agent (OD-14). Values are typed as strings, as in [`crate::inbox`], so a
//! misspelled policy is reported naming its key where it is read instead of
//! dropping the whole configuration layer at schema validation.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// `[upgrades]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct UpgradesConfig {
    /// What an agent upgrade does to running sessions: `new-sessions` (the
    /// default) leaves them on their executable until they end or someone
    /// runs `ah upgrade <agent>`; `eager` upgrades each at its next safe
    /// checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_policy: Option<String>,

    /// How long an upgrade at a checkpoint may wait for background work and
    /// watchers to end before it proceeds and captures them: a duration (`0`,
    /// the default, does not wait).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_for_background: Option<String>,

    /// Per agent (`claude`, `codex`, …), overriding `agent-policy`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, AgentUpgradesConfig>,
}

/// `[upgrades.agents.<agent>]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AgentUpgradesConfig {
    /// `new-sessions` or `eager`, for this agent only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
}

/// What an agent upgrade does to the running sessions of that agent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentUpgradePolicy {
    /// Running sessions keep their executable; new sessions use the new one.
    #[default]
    NewSessions,
    /// Each running session upgrades at its next safe checkpoint.
    Eager,
}

impl AgentUpgradePolicy {
    /// The configuration word.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NewSessions => "new-sessions",
            Self::Eager => "eager",
        }
    }
}

impl std::fmt::Display for AgentUpgradePolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for AgentUpgradePolicy {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim() {
            "new-sessions" => Ok(Self::NewSessions),
            "eager" => Ok(Self::Eager),
            other => Err(format!(
                "`{other}` is not an agent upgrade policy; use `new-sessions` or `eager`"
            )),
        }
    }
}

impl UpgradesConfig {
    /// The `[upgrades]` section of a resolved configuration document; the
    /// default section when it has none.
    pub fn from_resolved(resolved: &serde_json::Value) -> Result<Self, String> {
        match resolved.get("upgrades") {
            None | Some(serde_json::Value::Null) => Ok(Self::default()),
            Some(section) => serde_json::from_value(section.clone())
                .map_err(|e| format!("invalid [upgrades] section: {e}")),
        }
    }

    /// The policy for `agent`: its own `[upgrades.agents.<agent>] policy`,
    /// else `agent-policy`, else `new-sessions`. A value that is not a policy
    /// is an error naming its key.
    pub fn agent_policy_for(&self, agent: &str) -> Result<AgentUpgradePolicy, String> {
        if let Some(policy) = self.agents.get(agent).and_then(|agent| agent.policy.as_deref()) {
            return policy
                .parse()
                .map_err(|error| format!("upgrades.agents.{agent}.policy: {error}"));
        }
        match self.agent_policy.as_deref() {
            Some(policy) => {
                policy.parse().map_err(|error| format!("upgrades.agent-policy: {error}"))
            }
            None => Ok(AgentUpgradePolicy::default()),
        }
    }

    /// `wait-for-background`, zero when unset.
    pub fn wait_for_background(&self) -> Result<Duration, String> {
        match self.wait_for_background.as_deref() {
            Some(raw) => crate::duration::parse_config_duration(raw)
                .map_err(|error| format!("upgrades.wait-for-background: {error}")),
            None => Ok(Duration::ZERO),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The defaults: `new-sessions` for every agent, no wait.
    #[test]
    fn an_absent_section_is_new_sessions_without_waiting() {
        let config = UpgradesConfig::from_resolved(&serde_json::json!({})).unwrap();
        assert_eq!(
            config.agent_policy_for("claude"),
            Ok(AgentUpgradePolicy::NewSessions)
        );
        assert_eq!(config.wait_for_background(), Ok(Duration::ZERO));
    }

    /// A per-agent policy overrides `agent-policy` for that agent only, and
    /// `wait-for-background` takes the configuration duration syntax.
    #[test]
    fn a_per_agent_policy_overrides_the_agent_policy() {
        let config = UpgradesConfig::from_resolved(&serde_json::json!({
            "upgrades": {
                "agent-policy": "eager",
                "wait-for-background": "5m",
                "agents": {"codex": {"policy": "new-sessions"}},
            }
        }))
        .unwrap();
        assert_eq!(
            config.agent_policy_for("claude"),
            Ok(AgentUpgradePolicy::Eager)
        );
        assert_eq!(
            config.agent_policy_for("codex"),
            Ok(AgentUpgradePolicy::NewSessions)
        );
        assert_eq!(config.wait_for_background(), Ok(Duration::from_secs(300)));
    }

    /// A misspelled value is reported naming its key; an unknown key, such
    /// as a runner policy (OD-14), is refused by the section.
    #[test]
    fn bad_values_name_their_key_and_unknown_keys_are_refused() {
        let config = UpgradesConfig::from_resolved(&serde_json::json!({
            "upgrades": {
                "agent-policy": "asap",
                "wait-for-background": "soon",
                "agents": {"grok": {"policy": "never"}},
            }
        }))
        .unwrap();
        let error = config.agent_policy_for("claude").unwrap_err();
        assert!(error.starts_with("upgrades.agent-policy: "), "{error}");
        let error = config.agent_policy_for("grok").unwrap_err();
        assert!(
            error.starts_with("upgrades.agents.grok.policy: "),
            "{error}"
        );
        let error = config.wait_for_background().unwrap_err();
        assert!(
            error.starts_with("upgrades.wait-for-background: "),
            "{error}"
        );

        let refused = UpgradesConfig::from_resolved(&serde_json::json!({
            "upgrades": {"runner-policy": "eager"}
        }));
        assert!(refused.is_err(), "{refused:?}");
    }
}
