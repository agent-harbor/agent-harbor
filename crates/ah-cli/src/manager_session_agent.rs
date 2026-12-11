// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolution of `manager.agent` and `manager.model`, the agent and model of
//! the server's Manager session (`specs/Configuration.md` → `[manager]`
//! Section; `specs/Manager-Agent.md` § The evaluation scheduler).
//!
//! Both keys participate in the standard precedence chain: the flag
//! (`--manager-agent`, `--manager-model`), the `--config` file, the
//! environment (`AH_MANAGER_AGENT`, `AH_MANAGER_MODEL`), then the repo-user,
//! repo, user and system `[manager] agent` / `[manager] model`. The
//! environment and the files spell them differently, so they are read from the
//! provenance ([`crate::layered_setting`]). Their defaults come from
//! `default-agents` and are applied after the merge, by
//! [`ah_core::agent_selection::choose_manager_agent`].

use crate::layered_setting::LayeredSetting;
use ah_core::agent_selection::{ManagerAgentChoice, NoManagerAgent, choose_manager_agent};
use ah_domain_types::AgentSoftware;
use anyhow::Result;
use config_core::provenance::Provenance;

/// The environment variable that sets `manager.agent` below the flag.
pub const MANAGER_AGENT_ENV_VAR: &str = "AH_MANAGER_AGENT";

/// The environment variable that sets `manager.model` below the flag.
pub const MANAGER_MODEL_ENV_VAR: &str = "AH_MANAGER_MODEL";

const MANAGER_AGENT_SETTING: LayeredSetting = LayeredSetting {
    env_var: MANAGER_AGENT_ENV_VAR,
    // `AH_` stripped and kebab-cased by the environment layer.
    env_key: "manager-agent",
    env_label: "Manager agent",
    file_key: "manager.agent",
    file_label: "[manager] agent",
    expected: "an agent as --agent spells it",
};

const MANAGER_MODEL_SETTING: LayeredSetting = LayeredSetting {
    env_var: MANAGER_MODEL_ENV_VAR,
    env_key: "manager-model",
    env_label: "Manager model",
    file_key: "manager.model",
    file_label: "[manager] model",
    expected: "a model name",
};

/// The environment variable that sets `manager.model-fallback`.
pub const MANAGER_MODEL_FALLBACK_ENV_VAR: &str = "AH_MANAGER_MODEL_FALLBACK";

const MANAGER_MODEL_FALLBACK_SETTING: LayeredSetting = LayeredSetting {
    env_var: MANAGER_MODEL_FALLBACK_ENV_VAR,
    env_key: "manager-model-fallback",
    env_label: "Manager model fallback",
    file_key: "manager.model-fallback",
    file_label: "[manager] model-fallback",
    expected: "true or false",
};

/// `manager.model-fallback` as the precedence chain resolved it (the
/// `--config` file, `AH_MANAGER_MODEL_FALLBACK`, then the repo-user, repo,
/// user and system `[manager] model-fallback`): whether Claude Code may run a
/// Manager session on another model when its own is refused. `true` when no
/// layer sets it. A value that is not a boolean, in any layer, is an error
/// naming its layer.
pub fn layered_model_fallback(provenance: &Provenance) -> Result<bool> {
    Ok(MANAGER_MODEL_FALLBACK_SETTING
        .effective_flag::<bool>(provenance)?
        .is_none_or(|(_, fallback)| fallback))
}

/// The environment variable that sets `manager.claim-lifetime`.
pub const MANAGER_CLAIM_LIFETIME_ENV_VAR: &str = "AH_MANAGER_CLAIM_LIFETIME";

const MANAGER_CLAIM_LIFETIME_SETTING: LayeredSetting = LayeredSetting {
    env_var: MANAGER_CLAIM_LIFETIME_ENV_VAR,
    env_key: "manager-claim-lifetime",
    env_label: "Manager claim lifetime",
    file_key: "manager.claim-lifetime",
    file_label: "[manager] claim-lifetime",
    expected: "a duration above zero such as 10m",
};

/// A `manager.claim-lifetime` value: a duration in the configuration syntax,
/// above zero. A zero lifetime would lapse every claim as it is taken and
/// cancel every evaluation before the Manager could reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClaimLifetime(std::time::Duration);

impl std::str::FromStr for ClaimLifetime {
    type Err = String;

    fn from_str(raw: &str) -> std::result::Result<Self, Self::Err> {
        match ah_config_types::duration::parse_config_duration(raw) {
            Ok(lifetime) if lifetime.is_zero() => {
                Err("a claim lifetime must be above zero".to_string())
            }
            Ok(lifetime) => Ok(Self(lifetime)),
            Err(error) => Err(format!("{raw:?} is not a duration such as 10m: {error}")),
        }
    }
}

/// `manager.claim-lifetime` as the precedence chain resolved it (the
/// `--config` file, `AH_MANAGER_CLAIM_LIFETIME`, then the repo-user, repo,
/// user and system `[manager] claim-lifetime`); `None` when no layer sets it,
/// and the 10-minute default applies. A value that is not a duration, or is
/// zero, is an error naming its layer.
pub fn layered_claim_lifetime(provenance: &Provenance) -> Result<Option<std::time::Duration>> {
    Ok(MANAGER_CLAIM_LIFETIME_SETTING
        .effective::<ClaimLifetime>(provenance)?
        .map(|(_, ClaimLifetime(lifetime))| lifetime))
}

/// The environment variable that sets `manager.acting-lifetime`.
pub const MANAGER_ACTING_LIFETIME_ENV_VAR: &str = "AH_MANAGER_ACTING_LIFETIME";

const MANAGER_ACTING_LIFETIME_SETTING: LayeredSetting = LayeredSetting {
    env_var: MANAGER_ACTING_LIFETIME_ENV_VAR,
    env_key: "manager-acting-lifetime",
    env_label: "Manager acting lifetime",
    file_key: "manager.acting-lifetime",
    file_label: "[manager] acting-lifetime",
    expected: "a duration above zero such as 1h",
};

/// A `manager.acting-lifetime` value: a duration in the configuration
/// syntax, above zero. It is a cache lifetime, the one the evaluation
/// scheduler's acting point is measured from, and no cache lives for no
/// time. A lifetime at or below the one-minute fire margin is valid: the
/// Manager then acts on an item as it enters the inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActingLifetime(std::time::Duration);

impl std::str::FromStr for ActingLifetime {
    type Err = String;

    fn from_str(raw: &str) -> std::result::Result<Self, Self::Err> {
        match ah_config_types::duration::parse_config_duration(raw) {
            Ok(lifetime) if lifetime.is_zero() => {
                Err("an acting lifetime must be above zero".to_string())
            }
            Ok(lifetime) => Ok(Self(lifetime)),
            Err(error) => Err(format!("{raw:?} is not a duration such as 1h: {error}")),
        }
    }
}

/// `manager.acting-lifetime` as the precedence chain resolved it (the
/// `--config` file, `AH_MANAGER_ACTING_LIFETIME`, then the repo-user, repo,
/// user and system `[manager] acting-lifetime`); `None` when no layer sets
/// it, and the 1-hour default applies. A value that is not a duration, or is
/// zero, is an error naming its layer.
pub fn layered_acting_lifetime(provenance: &Provenance) -> Result<Option<std::time::Duration>> {
    Ok(MANAGER_ACTING_LIFETIME_SETTING
        .effective::<ActingLifetime>(provenance)?
        .map(|(_, ActingLifetime(lifetime))| lifetime))
}

/// The environment variable that sets `manager.acting-bias`.
pub const MANAGER_ACTING_BIAS_ENV_VAR: &str = "AH_MANAGER_ACTING_BIAS";

const MANAGER_ACTING_BIAS_SETTING: LayeredSetting = LayeredSetting {
    env_var: MANAGER_ACTING_BIAS_ENV_VAR,
    env_key: "manager-acting-bias",
    env_label: "Manager acting bias",
    file_key: "manager.acting-bias",
    file_label: "[manager] acting-bias",
    expected: "a number from 0.0 to 1.0 such as 0.5",
};

/// A `manager.acting-bias` value: an autonomy bias, a number from 0.0 to
/// 1.0 inclusive, the range the autonomy curve takes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ActingBias(f64);

impl std::str::FromStr for ActingBias {
    type Err = String;

    fn from_str(raw: &str) -> std::result::Result<Self, Self::Err> {
        match raw.trim().parse::<f64>() {
            Ok(bias) if (0.0..=1.0).contains(&bias) => Ok(Self(bias)),
            Ok(_) => Err(format!("an acting bias must be from 0.0 to 1.0, not {raw}")),
            Err(error) => Err(format!("{raw:?} is not a number such as 0.5: {error}")),
        }
    }
}

/// `manager.acting-bias` as the precedence chain resolved it (the
/// `--config` file, `AH_MANAGER_ACTING_BIAS`, then the repo-user, repo, user
/// and system `[manager] acting-bias`, written as a TOML number or a
/// string); `None` when no layer sets it, and the 0.5 default applies. A
/// value that is not a number from 0.0 to 1.0 is an error naming its layer.
pub fn layered_acting_bias(provenance: &Provenance) -> Result<Option<f64>> {
    Ok(MANAGER_ACTING_BIAS_SETTING
        .effective_count::<ActingBias>(provenance)?
        .map(|(_, ActingBias(bias))| bias))
}

/// The environment variable that sets `manager.account`.
pub const MANAGER_ACCOUNT_ENV_VAR: &str = "AH_MANAGER_ACCOUNT";

const MANAGER_ACCOUNT_SETTING: LayeredSetting = LayeredSetting {
    env_var: MANAGER_ACCOUNT_ENV_VAR,
    env_key: "manager-account",
    env_label: "Manager account",
    file_key: "manager.account",
    file_label: "[manager] account",
    expected: "an account as --account names it",
};

/// A `manager.account` value: an account name, as `--account` takes it. A
/// blank one is refused, since it would name no account and leave each launch
/// of the Manager to pick its own, which is what the key exists to prevent.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ManagerAccount(String);

impl std::str::FromStr for ManagerAccount {
    type Err = String;

    fn from_str(raw: &str) -> std::result::Result<Self, Self::Err> {
        let name = raw.trim();
        if name.is_empty() {
            return Err("a Manager account must name an account".to_string());
        }
        Ok(Self(name.to_string()))
    }
}

/// `manager.account` as the precedence chain resolved it (the `--config`
/// file, `AH_MANAGER_ACCOUNT`, then the repo-user, repo, user and system
/// `[manager] account`): the account every launch of the Manager's sessions
/// names, so a baseline and its forks share one provider prompt cache
/// (`specs/Configuration.md` → `[manager]` Section). `None` when no layer sets
/// it. A blank value, or one that is not a string, is an error naming its
/// layer.
pub fn layered_manager_account(provenance: &Provenance) -> Result<Option<String>> {
    Ok(MANAGER_ACCOUNT_SETTING
        .effective::<ManagerAccount>(provenance)?
        .map(|(_, ManagerAccount(name))| name))
}

/// The environment variable that sets `manager.executor`.
pub const MANAGER_EXECUTOR_ENV_VAR: &str = "AH_MANAGER_EXECUTOR";

const MANAGER_EXECUTOR_SETTING: LayeredSetting = LayeredSetting {
    env_var: MANAGER_EXECUTOR_ENV_VAR,
    env_key: "manager-executor",
    env_label: "Manager executor",
    file_key: "manager.executor",
    file_label: "[manager] executor",
    expected: "an executor name or id as --executor names one",
};

/// A `manager.executor` value: an executor name or id, as `ah task create
/// --executor` takes it. A blank one is refused: it names no executor.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ManagerExecutor(String);

impl std::str::FromStr for ManagerExecutor {
    type Err = String;

    fn from_str(raw: &str) -> std::result::Result<Self, Self::Err> {
        let name = raw.trim();
        if name.is_empty() {
            return Err("a Manager executor must name an executor".to_string());
        }
        Ok(Self(name.to_string()))
    }
}

/// `manager.executor` as the precedence chain resolved it, read as
/// `manager.account` is ([`layered_manager_account`]): the executor an
/// unpinned Manager session runs on (`specs/Configuration.md` → `[manager]`
/// Section; `specs/Manager-Agent.md` FM-AREQ51). `None` when no layer sets
/// it. A blank value, or one that is not a string, is an error naming its
/// layer.
pub fn layered_manager_executor(provenance: &Provenance) -> Result<Option<String>> {
    Ok(MANAGER_EXECUTOR_SETTING
        .effective::<ManagerExecutor>(provenance)?
        .map(|(_, ManagerExecutor(name))| name))
}

/// The environment variable that sets `manager.acp-command`.
pub const MANAGER_ACP_COMMAND_ENV_VAR: &str = "AH_MANAGER_ACP_COMMAND";

const MANAGER_ACP_COMMAND_SETTING: LayeredSetting = LayeredSetting {
    env_var: MANAGER_ACP_COMMAND_ENV_VAR,
    env_key: "manager-acp-command",
    env_label: "Manager ACP command",
    file_key: "manager.acp-command",
    file_label: "[manager] acp-command",
    expected: "an ACP agent command as --acp-agent-cmd names it",
};

/// A `manager.acp-command` value: an ACP agent's command line, as
/// `--acp-agent-cmd` takes it. A blank one is refused: it names no agent.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ManagerAcpCommand(String);

impl std::str::FromStr for ManagerAcpCommand {
    type Err = String;

    fn from_str(raw: &str) -> std::result::Result<Self, Self::Err> {
        let command = raw.trim();
        if command.is_empty() {
            return Err("a Manager ACP command must name a command".to_string());
        }
        Ok(Self(command.to_string()))
    }
}

/// `manager.acp-command` as the precedence chain resolved it, read as
/// `manager.account` is ([`layered_manager_account`]): the command of the
/// ACP agent the Manager runs when `manager.agent` is `acp`
/// (`specs/Configuration.md` → `[manager]` Section). `None` when no layer
/// sets it; a blank value, or one that is not a string, is an error naming
/// its layer.
pub fn layered_manager_acp_command(provenance: &Provenance) -> Result<Option<String>> {
    Ok(MANAGER_ACP_COMMAND_SETTING
        .effective::<ManagerAcpCommand>(provenance)?
        .map(|(_, ManagerAcpCommand(command))| command))
}

/// The environment variable that sets `manager.event-forking-ttl`.
pub const MANAGER_EVENT_FORKING_TTL_ENV_VAR: &str = "AH_MANAGER_EVENT_FORKING_TTL";
/// The environment variable that sets `manager.max-tokens-in-fork`.
pub const MANAGER_MAX_TOKENS_IN_FORK_ENV_VAR: &str = "AH_MANAGER_MAX_TOKENS_IN_FORK";
/// The environment variable that sets `manager.busy-fork-policy`.
pub const MANAGER_BUSY_FORK_POLICY_ENV_VAR: &str = "AH_MANAGER_BUSY_FORK_POLICY";

const MANAGER_EVENT_FORKING_TTL_SETTING: LayeredSetting = LayeredSetting {
    env_var: MANAGER_EVENT_FORKING_TTL_ENV_VAR,
    env_key: "manager-event-forking-ttl",
    env_label: "Manager event-forking TTL",
    file_key: "manager.event-forking-ttl",
    file_label: "[manager] event-forking-ttl",
    expected: "a duration such as 0s or 10m",
};

const MANAGER_MAX_TOKENS_IN_FORK_SETTING: LayeredSetting = LayeredSetting {
    env_var: MANAGER_MAX_TOKENS_IN_FORK_ENV_VAR,
    env_key: "manager-max-tokens-in-fork",
    env_label: "Manager max tokens in fork",
    file_key: "manager.max-tokens-in-fork",
    file_label: "[manager] max-tokens-in-fork",
    expected: "a positive token count such as 60000",
};

const MANAGER_BUSY_FORK_POLICY_SETTING: LayeredSetting = LayeredSetting {
    env_var: MANAGER_BUSY_FORK_POLICY_ENV_VAR,
    env_key: "manager-busy-fork-policy",
    env_label: "Manager busy-fork policy",
    file_key: "manager.busy-fork-policy",
    file_label: "[manager] busy-fork-policy",
    expected: "new-fork or queue",
};

/// A `manager.event-forking-ttl` value: a duration in the configuration
/// syntax; zero is one fresh fork per event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EventForkingTtl(std::time::Duration);

impl std::str::FromStr for EventForkingTtl {
    type Err = String;

    fn from_str(raw: &str) -> std::result::Result<Self, Self::Err> {
        ah_config_types::duration::parse_config_duration(raw)
            .map(Self)
            .map_err(|error| format!("{raw:?} is not a duration such as 10m: {error}"))
    }
}

/// A `manager.max-tokens-in-fork` value: a token count above zero. A zero
/// limit would let no fork take a second event, which is what a zero TTL is
/// for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MaxTokensInFork(u64);

impl std::str::FromStr for MaxTokensInFork {
    type Err = String;

    fn from_str(raw: &str) -> std::result::Result<Self, Self::Err> {
        match raw.trim().parse::<u64>() {
            Ok(0) => Err("a token limit must be above zero".to_string()),
            Ok(tokens) => Ok(Self(tokens)),
            Err(error) => Err(format!("{raw:?} is not a token count: {error}")),
        }
    }
}

/// The flags of `manager.event-forking-ttl`, `manager.max-tokens-in-fork`
/// and `manager.busy-fork-policy` (`specs/Configuration.md` → `[manager]`
/// Section), on the commands that start the server. They outrank every
/// layer. Kept as text so a malformed value is logged and its default
/// applied, as the layers' are, rather than keeping the server from
/// starting.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct ManagerForkFlags {
    /// How long a Manager event fork may take further events, from its
    /// creation (`0s`: one fresh fork per event).
    #[arg(long = "manager-event-forking-ttl", value_name = "DURATION")]
    pub event_forking_ttl: Option<String>,
    /// The context size, in tokens, past which a Manager event fork takes no
    /// further event.
    #[arg(long = "manager-max-tokens-in-fork", value_name = "TOKENS")]
    pub max_tokens_in_fork: Option<String>,
    /// What an event does while the live event fork is busy: `new-fork` or
    /// `queue`.
    #[arg(long = "manager-busy-fork-policy", value_name = "POLICY")]
    pub busy_fork_policy: Option<String>,
}

/// One lifetime setting from its flag, else the layers, else `default`. A
/// malformed value is logged, naming its flag or layer, and the default
/// applies (`specs/Configuration.md`: it never keeps the server from
/// starting). A `count` may be written in a file as a TOML number.
fn fork_setting<T>(
    flag: Option<&str>,
    flag_name: &str,
    setting: &LayeredSetting,
    provenance: &Provenance,
    count: bool,
    default: T,
) -> T
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    if let Some(raw) = flag {
        return match raw.parse::<T>() {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(flag = flag_name, %error, "invalid value; the default applies");
                default
            }
        };
    }
    let layered = if count {
        setting.effective_count::<T>(provenance)
    } else {
        setting.effective::<T>(provenance)
    };
    match layered {
        Ok(Some((_, value))) => value,
        Ok(None) => default,
        Err(error) => {
            tracing::warn!(key = setting.file_key, error = %format!("{error:#}"), "the default applies");
            default
        }
    }
}

/// How long the Manager's sessions live, from `flags`, then the layers of
/// `config` (`specs/Manager-Agent.md` FM-AREQ25, FM-AREQ27): the three
/// event-fork keys, and the fleet manager's `conversation-stickiness-secs`.
pub fn resolve_event_forks(
    flags: &ManagerForkFlags,
    config: &crate::config::ConfigResult,
) -> ah_rest_server::manager_event_forks::EventForkSettings {
    use ah_rest_server::manager_event_forks::{BusyForkPolicy, EventForkSettings};
    let defaults = EventForkSettings::default();
    let provenance = &config.provenance;
    let EventForkingTtl(ttl) = fork_setting(
        flags.event_forking_ttl.as_deref(),
        "--manager-event-forking-ttl",
        &MANAGER_EVENT_FORKING_TTL_SETTING,
        provenance,
        false,
        EventForkingTtl(defaults.ttl),
    );
    let MaxTokensInFork(max_tokens_in_fork) = fork_setting(
        flags.max_tokens_in_fork.as_deref(),
        "--manager-max-tokens-in-fork",
        &MANAGER_MAX_TOKENS_IN_FORK_SETTING,
        provenance,
        true,
        MaxTokensInFork(defaults.max_tokens_in_fork),
    );
    let busy_fork_policy: BusyForkPolicy = fork_setting(
        flags.busy_fork_policy.as_deref(),
        "--manager-busy-fork-policy",
        &MANAGER_BUSY_FORK_POLICY_SETTING,
        provenance,
        false,
        defaults.busy_fork_policy,
    );
    let conversation_stickiness = config
        .resolved_json
        .pointer("/fleet_manager/conversation-stickiness-secs")
        .and_then(serde_json::Value::as_u64)
        .map_or(
            defaults.conversation_stickiness,
            std::time::Duration::from_secs,
        );
    EventForkSettings {
        ttl,
        max_tokens_in_fork,
        busy_fork_policy,
        conversation_stickiness,
    }
}

/// The agent UI style the Manager's sessions follow: `task.agent-ui-style`
/// (alias `output-flavor`) as the layers resolved it, the key that picks ACP
/// or the native TUI for every session (`specs/Configuration.md`;
/// `specs/Manager-Agent.md` § Mechanism selection follows the session UI
/// style). `native` when no layer sets it; a value that is not a style is an
/// error naming the key.
pub fn layered_agent_ui_style(
    resolved: &serde_json::Value,
) -> Result<ah_domain_types::AgentUiStyle> {
    let value = ["/task/agent-ui-style", "/task/output-flavor"]
        .iter()
        .find_map(|pointer| resolved.pointer(pointer));
    match value {
        None => Ok(ah_domain_types::AgentUiStyle::Native),
        Some(serde_json::Value::String(style)) => style
            .parse()
            .map_err(|error: String| anyhow::anyhow!("task.agent-ui-style: {error}")),
        Some(other) => Err(anyhow::anyhow!(
            "task.agent-ui-style: expected native or ah, found {other}"
        )),
    }
}

/// The two keys as the precedence chain resolved them, before the defaults.
///
/// `flag_agent` and `flag_model` are `--manager-agent` and `--manager-model`
/// where the command has them. A value of the wrong type in any layer is an
/// error naming the layer.
pub fn layered_manager_agent(
    flag_agent: Option<&str>,
    flag_model: Option<&str>,
    provenance: &Provenance,
) -> Result<(Option<String>, Option<String>)> {
    let agent = MANAGER_AGENT_SETTING.effective::<String>(provenance)?;
    let model = MANAGER_MODEL_SETTING.effective::<String>(provenance)?;
    Ok((
        flag_agent.map(str::to_string).or(agent.map(|(_, value)| value)),
        flag_model.map(str::to_string).or(model.map(|(_, value)| value)),
    ))
}

/// The Manager session's agent and model from a loaded configuration: the
/// layered keys, defaulted from the merged document's `default-agents`.
pub fn resolve_manager_agent(
    flag_agent: Option<&str>,
    flag_model: Option<&str>,
    config: &crate::config::ConfigResult,
    is_available: &dyn Fn(AgentSoftware) -> bool,
) -> Result<std::result::Result<ManagerAgentChoice, NoManagerAgent>> {
    let (agent, model) = layered_manager_agent(flag_agent, flag_model, &config.provenance)?;
    Ok(choose_manager_agent(
        agent.as_deref(),
        model.as_deref(),
        &config.resolved_json,
        is_available,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(format!("{name}.toml"));
        std::fs::write(&path, body).expect("write layer");
        path
    }

    /// One layer's `[manager]` body, or a layer that says nothing about it.
    fn body(agent: Option<&str>, model: Option<&str>) -> String {
        let mut body = String::new();
        if agent.is_some() || model.is_some() {
            body.push_str("[manager]\n");
        }
        if let Some(agent) = agent {
            body.push_str(&format!("agent = \"{agent}\"\n"));
        }
        if let Some(model) = model {
            body.push_str(&format!("model = \"{model}\"\n"));
        }
        if body.is_empty() {
            body.push_str("ui = \"tui\"\n");
        }
        body
    }

    /// Load the user and repo file layers, an optional `--config` file and the
    /// two environment variables through the real loader, and resolve the
    /// keys. `#[serial]`: the loader reads the process environment.
    fn layered(
        dir: &Path,
        user: String,
        repo: String,
        cli_config: Option<String>,
        env: (Option<&str>, Option<&str>),
        flags: (Option<&str>, Option<&str>),
    ) -> Result<(Option<String>, Option<String>)> {
        let paths = config_core::paths::Paths {
            system: write(dir, "system", &body(None, None)),
            user: write(dir, "user", &user),
            repo: Some(write(dir, "repo", &repo)),
            repo_user: Some(write(dir, "repo-user", &body(None, None))),
            cli_config: cli_config.map(|body| write(dir, "cli", &body)),
        };
        let _env = crate::test_env::EnvSnapshot::take();
        for (var, value) in [
            (MANAGER_AGENT_ENV_VAR, env.0),
            (MANAGER_MODEL_ENV_VAR, env.1),
        ] {
            match value {
                Some(value) => unsafe { std::env::set_var(var, value) },
                None => unsafe { std::env::remove_var(var) },
            }
        }
        let resolved = config_core::load_all(&paths, None).expect("load layers");
        assert!(
            resolved.layer_errors.is_empty(),
            "every layer must load with [manager] agent/model and AH_MANAGER_*: {:?}",
            resolved.layer_errors
        );
        layered_manager_agent(flags.0, flags.1, &resolved.provenance)
    }

    fn some(agent: &str, model: &str) -> (Option<String>, Option<String>) {
        (Some(agent.to_string()), Some(model.to_string()))
    }

    /// `--manager-agent` / `--manager-model` beat the `--config` file, which
    /// beats `AH_MANAGER_AGENT` / `AH_MANAGER_MODEL`, which beat the repo and
    /// user `[manager] agent` / `model`; each key resolves on its own.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Configuration.md#manager-section
    #[test]
    #[serial_test::serial(env)]
    fn test_manager_agent_and_model_follow_the_precedence_chain() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        let none = || body(None, None);

        assert_eq!(
            layered(dir, none(), none(), None, (None, None), (None, None)).unwrap(),
            (None, None),
            "nothing set: both left to the default-agents defaults"
        );
        assert_eq!(
            layered(
                dir,
                body(Some("codex"), Some("u")),
                none(),
                None,
                (None, None),
                (None, None)
            )
            .unwrap(),
            some("codex", "u"),
            "the user file"
        );
        assert_eq!(
            layered(
                dir,
                body(Some("codex"), Some("u")),
                body(Some("claude"), None),
                None,
                (None, None),
                (None, None)
            )
            .unwrap(),
            some("claude", "u"),
            "the repo beats the user, key by key"
        );
        assert_eq!(
            layered(
                dir,
                body(Some("codex"), Some("u")),
                body(Some("claude"), Some("r")),
                None,
                (Some("gemini"), Some("e")),
                (None, None)
            )
            .unwrap(),
            some("gemini", "e"),
            "the environment beats the files"
        );
        assert_eq!(
            layered(
                dir,
                none(),
                none(),
                Some(body(Some("opencode"), Some("c"))),
                (Some("gemini"), Some("e")),
                (None, None)
            )
            .unwrap(),
            some("opencode", "c"),
            "the --config file beats the environment"
        );
        assert_eq!(
            layered(
                dir,
                none(),
                none(),
                Some(body(Some("opencode"), Some("c"))),
                (Some("gemini"), Some("e")),
                (Some("claude"), Some("f"))
            )
            .unwrap(),
            some("claude", "f"),
            "the flags beat everything"
        );
    }

    /// A value that is not a string is an error naming its layer.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Configuration.md#manager-section
    #[test]
    #[serial_test::serial(env)]
    fn test_manager_agent_of_the_wrong_type_names_its_layer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let error = layered(
            dir.path(),
            "[manager]\nagent = 3\n".to_string(),
            body(None, None),
            None,
            (None, None),
            (None, None),
        )
        .expect_err("a number is not an agent");
        let message = format!("{error:#}");
        assert!(message.contains("[manager] agent"), "{message}");
        assert!(message.contains("user"), "{message}");
    }

    /// The claim lifetime's layers through the real loader: the user file's
    /// `[manager]` body, and `AH_MANAGER_CLAIM_LIFETIME`.
    fn claim_lifetime(
        dir: &Path,
        user: &str,
        env: Option<&str>,
    ) -> Result<Option<std::time::Duration>> {
        let paths = config_core::paths::Paths {
            system: write(dir, "system", &body(None, None)),
            user: write(dir, "user", user),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        let _env = crate::test_env::EnvSnapshot::take();
        match env {
            Some(value) => unsafe { std::env::set_var(MANAGER_CLAIM_LIFETIME_ENV_VAR, value) },
            None => unsafe { std::env::remove_var(MANAGER_CLAIM_LIFETIME_ENV_VAR) },
        }
        let resolved = config_core::load_all(&paths, None).expect("load layers");
        assert!(
            resolved.layer_errors.is_empty(),
            "every layer must load with [manager] claim-lifetime: {:?}",
            resolved.layer_errors
        );
        layered_claim_lifetime(&resolved.provenance)
    }

    /// `manager.claim-lifetime` is read from the files and the environment,
    /// the environment above the user file; unset, it is left to the
    /// 10-minute default.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Configuration.md#manager-section
    #[test]
    #[serial_test::serial(env)]
    fn test_the_claim_lifetime_follows_the_precedence_chain() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        let minutes = |m: u64| Some(std::time::Duration::from_secs(m * 60));
        assert_eq!(claim_lifetime(dir, &body(None, None), None).unwrap(), None);
        assert_eq!(
            claim_lifetime(dir, "[manager]\nclaim-lifetime = \"5m\"\n", None).unwrap(),
            minutes(5),
            "the user file"
        );
        assert_eq!(
            claim_lifetime(dir, "[manager]\nclaim-lifetime = \"5m\"\n", Some("20m")).unwrap(),
            minutes(20),
            "the environment beats the user file"
        );
    }

    /// The acting lifetime's and acting bias's layers through the real
    /// loader: the user file's `[manager]` body, and
    /// `AH_MANAGER_ACTING_LIFETIME` / `AH_MANAGER_ACTING_BIAS`.
    fn acting(
        dir: &Path,
        user: &str,
        lifetime_env: Option<&str>,
        bias_env: Option<&str>,
    ) -> (Result<Option<std::time::Duration>>, Result<Option<f64>>) {
        let paths = config_core::paths::Paths {
            system: write(dir, "system", &body(None, None)),
            user: write(dir, "user", user),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        let _env = crate::test_env::EnvSnapshot::take();
        for (var, value) in [
            (MANAGER_ACTING_LIFETIME_ENV_VAR, lifetime_env),
            (MANAGER_ACTING_BIAS_ENV_VAR, bias_env),
        ] {
            match value {
                Some(value) => unsafe { std::env::set_var(var, value) },
                None => unsafe { std::env::remove_var(var) },
            }
        }
        let resolved = config_core::load_all(&paths, None).expect("load layers");
        assert!(
            resolved.layer_errors.is_empty(),
            "every layer must load with [manager] acting keys: {:?}",
            resolved.layer_errors
        );
        (
            layered_acting_lifetime(&resolved.provenance),
            layered_acting_bias(&resolved.provenance),
        )
    }

    /// `manager.acting-lifetime` and `manager.acting-bias` are read from the
    /// files and the environment, the environment above the user file; the
    /// bias as a TOML number or a string. Unset, they are left to the 1-hour
    /// and 0.5 defaults.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Configuration.md#manager-section
    #[test]
    #[serial_test::serial(env)]
    fn test_the_acting_keys_follow_the_precedence_chain() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        let (lifetime, bias) = acting(dir, &body(None, None), None, None);
        assert_eq!(lifetime.unwrap(), None);
        assert_eq!(bias.unwrap(), None);
        let user = "[manager]\nacting-lifetime = \"5m\"\nacting-bias = 0.75\n";
        let (lifetime, bias) = acting(dir, user, None, None);
        assert_eq!(
            lifetime.unwrap(),
            Some(std::time::Duration::from_secs(300)),
            "the user file"
        );
        assert_eq!(bias.unwrap(), Some(0.75), "the user file, as a number");
        let (lifetime, bias) = acting(dir, user, Some("30s"), Some("1"));
        assert_eq!(
            lifetime.unwrap(),
            Some(std::time::Duration::from_secs(30)),
            "the environment beats the user file"
        );
        assert_eq!(
            bias.unwrap(),
            Some(1.0),
            "the environment beats the user file"
        );
        let (_, bias) = acting(dir, "[manager]\nacting-bias = \"0\"\n", None, None);
        assert_eq!(bias.unwrap(), Some(0.0), "a string, at the range's end");
    }

    /// A zero acting lifetime, one that is not a duration, and an acting
    /// bias outside 0.0..=1.0 or not a number are refused, naming their
    /// layer.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Configuration.md#manager-section
    #[test]
    #[serial_test::serial(env)]
    fn test_a_bad_acting_lifetime_or_bias_names_its_layer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        for (user, env, layer) in [
            ("[manager]\nacting-lifetime = \"0s\"\n", None, "user"),
            ("[manager]\nacting-lifetime = \"soon\"\n", None, "user"),
            ("ui = \"tui\"\n", Some("0"), "AH_MANAGER_ACTING_LIFETIME"),
        ] {
            let error = acting(dir, user, env, None).0.expect_err("refused");
            let message = format!("{error:#}");
            assert!(
                message.contains("acting-lifetime") || message.contains("acting lifetime"),
                "{message}"
            );
            assert!(message.contains(layer), "{message}");
        }
        for (user, env, layer) in [
            ("[manager]\nacting-bias = 1.5\n", None, "user"),
            ("[manager]\nacting-bias = -0.1\n", None, "user"),
            ("[manager]\nacting-bias = \"half\"\n", None, "user"),
            ("ui = \"tui\"\n", Some("NaN"), "AH_MANAGER_ACTING_BIAS"),
        ] {
            let error = acting(dir, user, None, env).1.expect_err("refused");
            let message = format!("{error:#}");
            assert!(
                message.contains("acting-bias") || message.contains("acting bias"),
                "{message}"
            );
            assert!(message.contains(layer), "{message}");
        }
    }

    /// The account's layers through the real loader: the user file's
    /// `[manager]` body, and `AH_MANAGER_ACCOUNT`.
    fn account(dir: &Path, user: &str, env: Option<&str>) -> Result<Option<String>> {
        let paths = config_core::paths::Paths {
            system: write(dir, "system", &body(None, None)),
            user: write(dir, "user", user),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        let _env = crate::test_env::EnvSnapshot::take();
        match env {
            Some(value) => unsafe { std::env::set_var(MANAGER_ACCOUNT_ENV_VAR, value) },
            None => unsafe { std::env::remove_var(MANAGER_ACCOUNT_ENV_VAR) },
        }
        let resolved = config_core::load_all(&paths, None).expect("load layers");
        assert!(
            resolved.layer_errors.is_empty(),
            "every layer must load with [manager] account: {:?}",
            resolved.layer_errors
        );
        layered_manager_account(&resolved.provenance)
    }

    /// `manager.account` is read from the files and the environment, the
    /// environment above the user file; unset, no account is named.
    ///
    /// @spec specs/Configuration.md#manager-section
    #[test]
    #[serial_test::serial(env)]
    fn test_the_manager_account_follows_the_precedence_chain() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        assert_eq!(account(dir, &body(None, None), None).unwrap(), None);
        assert_eq!(
            account(dir, "[manager]\naccount = \"work\"\n", None).unwrap().as_deref(),
            Some("work"),
            "the user file"
        );
        assert_eq!(
            account(dir, "[manager]\naccount = \"work\"\n", Some("home"))
                .unwrap()
                .as_deref(),
            Some("home"),
            "the environment beats the user file"
        );
    }

    /// An account that is not a string, or is empty, is refused, naming its
    /// layer: an empty `--account` would name no account at all.
    ///
    /// @spec specs/Configuration.md#manager-section
    #[test]
    #[serial_test::serial(env)]
    fn test_a_malformed_manager_account_names_its_layer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        for (user, env, layer) in [
            ("[manager]\naccount = 3\n", None, "user"),
            ("[manager]\naccount = \"  \"\n", None, "user"),
            ("ui = \"tui\"\n", Some(""), "AH_MANAGER_ACCOUNT"),
        ] {
            let error = account(dir, user, env).expect_err("refused");
            let message = format!("{error:#}");
            assert!(message.contains("account"), "{message}");
            assert!(message.contains(layer), "{message}");
        }
    }

    /// The executor's layers through the real loader: the user file's
    /// `[manager]` body, and `AH_MANAGER_EXECUTOR`.
    fn executor(dir: &Path, user: &str, env: Option<&str>) -> Result<Option<String>> {
        let paths = config_core::paths::Paths {
            system: write(dir, "system", &body(None, None)),
            user: write(dir, "user", user),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        let _env = crate::test_env::EnvSnapshot::take();
        match env {
            Some(value) => unsafe { std::env::set_var(MANAGER_EXECUTOR_ENV_VAR, value) },
            None => unsafe { std::env::remove_var(MANAGER_EXECUTOR_ENV_VAR) },
        }
        let resolved = config_core::load_all(&paths, None).expect("load layers");
        assert!(
            resolved.layer_errors.is_empty(),
            "every layer must load with [manager] executor: {:?}",
            resolved.layer_errors
        );
        layered_manager_executor(&resolved.provenance)
    }

    /// `manager.executor` is read from the files and the environment, the
    /// environment above the user file; unset, no executor is named.
    ///
    /// @spec specs/Configuration.md#manager-section
    #[test]
    #[serial_test::serial(env)]
    fn test_the_manager_executor_follows_the_precedence_chain() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        assert_eq!(executor(dir, &body(None, None), None).unwrap(), None);
        assert_eq!(
            executor(dir, "[manager]\nexecutor = \"box-1\"\n", None).unwrap().as_deref(),
            Some("box-1"),
            "the user file"
        );
        assert_eq!(
            executor(dir, "[manager]\nexecutor = \"box-1\"\n", Some("box-2"))
                .unwrap()
                .as_deref(),
            Some("box-2"),
            "the environment beats the user file"
        );
    }

    /// An executor that is not a string, or is blank, is refused, naming its
    /// layer.
    ///
    /// @spec specs/Configuration.md#manager-section
    #[test]
    #[serial_test::serial(env)]
    fn test_a_malformed_manager_executor_names_its_layer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        for (user, env, layer) in [
            ("[manager]\nexecutor = 3\n", None, "user"),
            ("[manager]\nexecutor = \"  \"\n", None, "user"),
            ("ui = \"tui\"\n", Some(""), "AH_MANAGER_EXECUTOR"),
        ] {
            let error = executor(dir, user, env).expect_err("refused");
            let message = format!("{error:#}");
            assert!(message.contains("executor"), "{message}");
            assert!(message.contains(layer), "{message}");
        }
    }

    /// The ACP command's layers through the real loader: the user file's
    /// `[manager]` body, and `AH_MANAGER_ACP_COMMAND`.
    fn acp_command(dir: &Path, user: &str, env: Option<&str>) -> Result<Option<String>> {
        let paths = config_core::paths::Paths {
            system: write(dir, "system", &body(None, None)),
            user: write(dir, "user", user),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        let _env = crate::test_env::EnvSnapshot::take();
        match env {
            Some(value) => unsafe { std::env::set_var(MANAGER_ACP_COMMAND_ENV_VAR, value) },
            None => unsafe { std::env::remove_var(MANAGER_ACP_COMMAND_ENV_VAR) },
        }
        let resolved = config_core::load_all(&paths, None).expect("load layers");
        assert!(
            resolved.layer_errors.is_empty(),
            "every layer must load with [manager] acp-command: {:?}",
            resolved.layer_errors
        );
        layered_manager_acp_command(&resolved.provenance)
    }

    /// `manager.acp-command` is read from the files and the environment, the
    /// environment above the user file, trimmed; unset, it is `None`. A
    /// blank one, or one that is not a string, is refused naming its layer.
    ///
    /// @spec specs/Configuration.md#manager-section
    #[test]
    #[serial_test::serial(env)]
    fn test_the_manager_acp_command_follows_the_precedence_chain() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        assert_eq!(acp_command(dir, &body(None, None), None).unwrap(), None);
        let user = "[manager]\nacp-command = \" claude-code-acp \"\n";
        assert_eq!(
            acp_command(dir, user, None).unwrap().as_deref(),
            Some("claude-code-acp"),
            "the user file, trimmed"
        );
        assert_eq!(
            acp_command(dir, user, Some("agy acp")).unwrap().as_deref(),
            Some("agy acp"),
            "the environment beats the user file"
        );
        for (user, env, layer) in [
            ("[manager]\nacp-command = 3\n", None, "user"),
            ("[manager]\nacp-command = \"  \"\n", None, "user"),
            ("ui = \"tui\"\n", Some(" "), "AH_MANAGER_ACP_COMMAND"),
        ] {
            let error = acp_command(dir, user, env).expect_err("refused");
            let message = format!("{error:#}");
            assert!(message.contains(layer), "{message}");
        }
    }

    /// The UI style is read from `[task] agent-ui-style`, or its alias
    /// `output-flavor`; unset it is native, and a value that is not a style
    /// is refused naming the key.
    ///
    /// @spec specs/Manager-Agent.md#mechanism-selection-follows-the-session-ui-style
    #[test]
    fn test_the_agent_ui_style_is_read_from_the_task_section() {
        use ah_domain_types::AgentUiStyle;
        let style = |json: serde_json::Value| layered_agent_ui_style(&json);
        assert_eq!(style(serde_json::json!({})).unwrap(), AgentUiStyle::Native);
        assert_eq!(
            style(serde_json::json!({"task": {"agent-ui-style": "ah"}})).unwrap(),
            AgentUiStyle::Ah
        );
        assert_eq!(
            style(serde_json::json!({"task": {"output-flavor": "agent-harbor"}})).unwrap(),
            AgentUiStyle::Ah
        );
        for bad in [serde_json::json!("tui"), serde_json::json!(3)] {
            let error = style(serde_json::json!({"task": {"agent-ui-style": bad}})).unwrap_err();
            assert!(
                format!("{error:#}").contains("task.agent-ui-style"),
                "{error:#}"
            );
        }
    }

    /// A zero claim lifetime, or one that is not a duration, is refused,
    /// naming its layer.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Configuration.md#manager-section
    #[test]
    #[serial_test::serial(env)]
    fn test_a_zero_or_malformed_claim_lifetime_names_its_layer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        for (user, env, layer) in [
            ("[manager]\nclaim-lifetime = \"0m\"\n", None, "user"),
            ("[manager]\nclaim-lifetime = \"ten\"\n", None, "user"),
            ("ui = \"tui\"\n", Some("0"), "AH_MANAGER_CLAIM_LIFETIME"),
        ] {
            let error = claim_lifetime(dir, user, env).expect_err("refused");
            let message = format!("{error:#}");
            assert!(message.contains("claim"), "{message}");
            assert!(message.contains(layer), "{message}");
        }
    }

    /// `manager.model-fallback` is a switch: a TOML boolean in a file, its
    /// text in `AH_MANAGER_MODEL_FALLBACK`; `true` when nothing sets it; a
    /// value that is not a boolean is an error naming its layer (operator
    /// ruling 2026-12-10, `manager.model-fallback`).
    #[test]
    #[serial_test::serial(env)]
    fn test_manager_model_fallback_is_a_switch_defaulting_to_true() {
        let dir = tempfile::tempdir().expect("tempdir");
        let resolve = |user: &str, env: Option<&str>| -> Result<bool> {
            let paths = config_core::paths::Paths {
                system: write(dir.path(), "system", &body(None, None)),
                user: write(dir.path(), "user", user),
                repo: Some(write(dir.path(), "repo", &body(None, None))),
                repo_user: Some(write(dir.path(), "repo-user", &body(None, None))),
                cli_config: None,
            };
            let _env = crate::test_env::EnvSnapshot::take();
            match env {
                Some(value) => unsafe { std::env::set_var(MANAGER_MODEL_FALLBACK_ENV_VAR, value) },
                None => unsafe { std::env::remove_var(MANAGER_MODEL_FALLBACK_ENV_VAR) },
            }
            let resolved = config_core::load_all(&paths, None).expect("load layers");
            layered_model_fallback(&resolved.provenance)
        };
        assert!(
            resolve("ui = \"tui\"\n", None).unwrap(),
            "unset: the fallback stays"
        );
        assert!(
            !resolve("[manager]\nmodel-fallback = false\n", None).unwrap(),
            "a file's false"
        );
        assert!(
            resolve("[manager]\nmodel-fallback = true\n", None).unwrap(),
            "a file's true"
        );
        assert!(
            !resolve("ui = \"tui\"\n", Some("false")).unwrap(),
            "the environment's false"
        );
        assert!(
            resolve("[manager]\nmodel-fallback = false\n", Some("true")).unwrap(),
            "the environment outranks the user file"
        );
        let error = resolve("[manager]\nmodel-fallback = \"maybe\"\n", None)
            .expect_err("not a boolean")
            .to_string();
        assert!(error.contains("[manager] model-fallback"), "{error}");
    }
}
